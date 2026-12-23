import { useEffect, useMemo, useState } from 'react';
import { Layer, Tag, Tile } from '@carbon/react';
import { TableOfContents } from '@carbon/icons-react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { formatLocalDateTime } from '../../lib/localTime';
import { extractWikiToc } from '../../lib/wikiToc';
import type { Project } from '../../types/models';
import './workbench.scss';

export interface WikiTocSidebarProps {
  project: Project;
}

/**
 * Right-hand Wiki Table of Contents ("On this page") + current page metadata sidebar.
 */
export function WikiTocSidebar({ project }: WikiTocSidebarProps) {
  const t = useSliceT(PANEL_MESSAGES);
  const {
    wikiByProject,
    activeWikiSlugByProject,
    wikiDraftMode,
    wikiDraftGroup,
    wikiDraftBody,
  } = useStudio();

  const pages = wikiByProject[project.id] ?? [];
  const activeSlug = activeWikiSlugByProject[project.id] ?? pages[0]?.slug ?? '';
  const activePage = pages.find((p) => p.slug === activeSlug) ?? pages[0] ?? null;

  const isDraft = wikiDraftMode !== 'view';
  const markdown = isDraft ? wikiDraftBody : (activePage?.body ?? '');
  const tocItems = useMemo(() => extractWikiToc(markdown), [markdown]);

  const [activeId, setActiveId] = useState<string | null>(tocItems[0]?.id ?? null);

  useEffect(() => {
    setActiveId(tocItems[0]?.id ?? null);
  }, [activeSlug, wikiDraftMode, tocItems]);

  useEffect(() => {
    if (tocItems.length === 0) return;
    const scrollEl = document.querySelector<HTMLElement>('.gl-center > .gl-scroll');
    if (!scrollEl) return;

    const updateActiveHeading = () => {
      const containerTop = scrollEl.getBoundingClientRect().top;
      let current: string | null = tocItems[0]?.id ?? null;
      for (const item of tocItems) {
        const headingEl = document.getElementById(item.id);
        if (!headingEl) continue;
        if (headingEl.getBoundingClientRect().top <= containerTop + 96) {
          current = item.id;
        }
      }
      setActiveId(current);
    };

    scrollEl.addEventListener('scroll', updateActiveHeading, { passive: true });
    return () => {
      scrollEl.removeEventListener('scroll', updateActiveHeading);
    };
  }, [tocItems]);

  const handleJump = (id: string) => {
    setActiveId(id);
    const el = document.getElementById(id);
    if (el && typeof el.scrollIntoView === 'function') {
      el.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }
  };

  const displayGroup = isDraft ? wikiDraftGroup : activePage?.group;

  return (
    <div className="cb-wb-stack">
      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <div className="cb-wb-card-title">
            <TableOfContents size={16} aria-hidden="true" />
            <span>{t('wikiTocTitle')}</span>
          </div>
          {isDraft ? (
            <Tag type="warm-gray" size="sm">
              {t('wikiTocDraftBadge')}
            </Tag>
          ) : (
            <Tag type="cool-gray" size="sm">
              {tocItems.length}
            </Tag>
          )}
        </div>

        {tocItems.length > 0 ? (
          <nav aria-label={t('wikiTocTitle')}>
            <ul className="cb-wb-toc-list">
              {tocItems.map((item) => {
                const isSelected = activeId === item.id;
                const levelClass = `level-${Math.min(4, Math.max(1, item.level))}`;
                return (
                  <li key={item.id}>
                    <a
                      href={`#${item.id}`}
                      aria-current={isSelected ? 'location' : undefined}
                      className={`cb-wb-toc-link ${levelClass}${isSelected ? ' is-active' : ''}`}
                      onClick={(e) => {
                        e.preventDefault();
                        handleJump(item.id);
                      }}
                    >
                      {item.text}
                    </a>
                  </li>
                );
              })}
            </ul>
          </nav>
        ) : (
          <p className="cb-wb-helper">{t('wikiTocEmpty')}</p>
        )}
      </Tile>

      {(activePage || isDraft) && (
        <Tile className="cb-wb-card">
          <div className="cb-wb-card-head">
            <span className="cb-wb-card-title">{t('wikiPageInfoTitle')}</span>
            <Tag type="cool-gray" size="sm">
              {t('wikiPageSectionsCount', { count: tocItems.length })}
            </Tag>
          </div>

          <Layer withBackground>
            <div className="cb-wb-meta-rows">
              {displayGroup && (
                <div className="cb-wb-meta-row">
                  <span className="cb-wb-section-label">{t('wikiPageGroupLabel')}</span>
                  <div>
                    <Tag type="blue" size="sm">
                      {displayGroup}
                    </Tag>
                  </div>
                </div>
              )}

              {!isDraft && activePage && (
                <div className="cb-wb-meta-row">
                  <span className="cb-wb-section-label">{t('wikiPageUpdatedLabel')}</span>
                  <div className="cb-wb-meta-author">
                    <Avatar address={activePage.updatedBy} size="xs" />
                    <IdentityBadge address={activePage.updatedBy} />
                  </div>
                  <span className="cb-wb-card-sub">
                    {formatLocalDateTime(activePage.updatedAt)}
                  </span>
                </div>
              )}
            </div>
          </Layer>
        </Tile>
      )}
    </div>
  );
}

export default WikiTocSidebar;
