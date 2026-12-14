import { ListTree } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { formatLocalDateTime } from '../../lib/localTime';
import { extractWikiToc } from '../../lib/wikiToc';
import type { Project } from '../../types/models';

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
    <>
      <div className="gl-side-block">
        <div className="gl-side-head">
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: '5px' }}>
            <ListTree size={13} aria-hidden="true" />
            <span>{t('wikiTocTitle')}</span>
          </span>
          {isDraft ? (
            <span className="gl-badge warn">{t('wikiTocDraftBadge')}</span>
          ) : (
            <span className="gl-badge">{tocItems.length}</span>
          )}
        </div>

        {tocItems.length > 0 ? (
          <nav className="gl-wiki-toc-list" aria-label={t('wikiTocTitle')}>
            {tocItems.map((item) => {
              const isSelected = activeId === item.id;
              return (
                <a
                  key={item.id}
                  href={`#${item.id}`}
                  className={`gl-wiki-toc-link level-${item.level}${isSelected ? ' active' : ''}`}
                  onClick={(e) => {
                    e.preventDefault();
                    handleJump(item.id);
                  }}
                >
                  {item.text}
                </a>
              );
            })}
          </nav>
        ) : (
          <div className="gl-wiki-toc-empty">{t('wikiTocEmpty')}</div>
        )}
      </div>

      {(activePage || isDraft) && (
        <div className="gl-side-block">
          <div className="gl-side-head">
            <span>{t('wikiPageInfoTitle')}</span>
            <span className="gl-badge neutral">
              {t('wikiPageSectionsCount', { count: tocItems.length })}
            </span>
          </div>

          <div className="gl-wiki-info-rows">
            {displayGroup && (
              <div className="gl-wiki-info-row">
                <span className="gl-wiki-info-label">{t('wikiPageGroupLabel')}</span>
                <span className="gl-badge blue">{displayGroup}</span>
              </div>
            )}

            {!isDraft && activePage && (
              <div className="gl-wiki-info-row">
                <span className="gl-wiki-info-label">{t('wikiPageUpdatedLabel')}</span>
                <span className="gl-wiki-info-author">
                  <Avatar address={activePage.updatedBy} size="xs" />
                  <IdentityBadge address={activePage.updatedBy} />
                  <span className="mono">{formatLocalDateTime(activePage.updatedAt)}</span>
                </span>
              </div>
            )}
          </div>
        </div>
      )}
    </>
  );
}
