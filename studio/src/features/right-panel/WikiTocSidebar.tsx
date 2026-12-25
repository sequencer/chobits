import { memo, useEffect, useMemo, useState } from 'react';
import { Layer, Tile } from '@carbon/react';
import { FastTag as Tag } from '../../components/FastCarbon';
import { TableOfContents } from '@carbon/icons-react';
import { shallowEqual, useStudioSelector } from '../../api/studioContext';
import { useStudioDom } from '../../api/studioDomContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { formatLocalDateTime } from '../../lib/localTime';
import { extractWikiToc } from '../../lib/wikiToc';
import type { Project, ProjectWikiPage } from '../../types/models';
import './workbench.scss';

export interface WikiTocSidebarProps { project: Project }
const EMPTY_WIKI_PAGES: ProjectWikiPage[] = [];

export const WikiTocSidebar = memo(function WikiTocSidebar({ project }: WikiTocSidebarProps) {
  const t = useSliceT(PANEL_MESSAGES);
  const { pages, activeSlug, wikiDraftMode, wikiDraftGroup, wikiDraftBody } = useStudioSelector(
    (s) => ({
      pages: s.wikiByProject[project.id] ?? EMPTY_WIKI_PAGES,
      activeSlug: s.activeWikiSlugByProject[project.id] ?? '',
      wikiDraftMode: s.wikiDraftMode, wikiDraftGroup: s.wikiDraftGroup, wikiDraftBody: s.wikiDraftBody,
    }),
    shallowEqual,
  );

  const resolvedSlug = activeSlug || pages[0]?.slug || '';
  const activePage = pages.find((p) => p.slug === resolvedSlug) ?? pages[0] ?? null;
  const isDraft = wikiDraftMode !== 'view';
  const markdown = isDraft ? wikiDraftBody : (activePage?.body ?? '');
  const tocItems = useMemo(() => extractWikiToc(markdown), [markdown]);
  const [activeId, setActiveId] = useState<string | null>(tocItems[0]?.id ?? null);
  const { scrollContainerRef } = useStudioDom();

  useEffect(() => setActiveId(tocItems[0]?.id ?? null), [resolvedSlug, wikiDraftMode, tocItems]);

  useEffect(() => {
    if (tocItems.length === 0) return;
    const scrollEl = scrollContainerRef.current;
    if (!scrollEl) return;
    const onScroll = () => {
      const containerTop = scrollEl.getBoundingClientRect().top;
      let current: string | null = tocItems[0]?.id ?? null;
      for (const item of tocItems) {
        const el = document.getElementById(item.id);
        if (el && el.getBoundingClientRect().top <= containerTop + 96) current = item.id;
      }
      setActiveId(current);
    };
    scrollEl.addEventListener('scroll', onScroll, { passive: true });
    return () => scrollEl.removeEventListener('scroll', onScroll);
  }, [scrollContainerRef, tocItems]);

  const displayGroup = isDraft ? wikiDraftGroup : activePage?.group;

  return (
    <div className="cb-wb-stack">
      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <div className="cb-wb-card-title"><TableOfContents size={16} aria-hidden="true" /><span>{t('wikiTocTitle')}</span></div>
          <Tag type={isDraft ? 'warm-gray' : 'cool-gray'} size="sm">{isDraft ? t('wikiTocDraftBadge') : tocItems.length}</Tag>
        </div>

        {tocItems.length > 0 ? (
          <nav aria-label={t('wikiTocTitle')}>
            <ul className="cb-wb-toc-list">
              {tocItems.map((item) => {
                const isSelected = activeId === item.id;
                return (
                  <li key={item.id}>
                    <a
                      href={`#${item.id}`} aria-current={isSelected ? 'location' : undefined}
                      className={`cb-wb-toc-link level-${Math.min(4, Math.max(1, item.level))}${isSelected ? ' is-active' : ''}`}
                      onClick={(e) => {
                        e.preventDefault();
                        setActiveId(item.id);
                        document.getElementById(item.id)?.scrollIntoView?.({ behavior: 'smooth', block: 'start' });
                      }}
                    >
                      {item.text}
                    </a>
                  </li>
                );
              })}
            </ul>
          </nav>
        ) : <p className="cb-wb-helper">{t('wikiTocEmpty')}</p>}
      </Tile>

      {(activePage || isDraft) && (
        <Tile className="cb-wb-card">
          <div className="cb-wb-card-head">
            <span className="cb-wb-card-title">{t('wikiPageInfoTitle')}</span>
            <Tag type="cool-gray" size="sm">{t('wikiPageSectionsCount', { count: tocItems.length })}</Tag>
          </div>
          <Layer withBackground>
            <div className="cb-wb-meta-rows">
              {displayGroup && (
                <div className="cb-wb-meta-row">
                  <span className="cb-wb-section-label">{t('wikiPageGroupLabel')}</span>
                  <div><Tag type="blue" size="sm">{displayGroup}</Tag></div>
                </div>
              )}
              {!isDraft && activePage && (
                <div className="cb-wb-meta-row">
                  <span className="cb-wb-section-label">{t('wikiPageUpdatedLabel')}</span>
                  <div className="cb-wb-meta-author"><Avatar address={activePage.updatedBy} size="xs" /><IdentityBadge address={activePage.updatedBy} /></div>
                  <span className="cb-wb-card-sub">{formatLocalDateTime(activePage.updatedAt)}</span>
                </div>
              )}
            </div>
          </Layer>
        </Tile>
      )}
    </div>
  );
});

export default WikiTocSidebar;
