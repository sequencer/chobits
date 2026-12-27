import { ArrowUpRight, Forum, Roadmap, Settings } from '@carbon/icons-react';
import { useStudioActions } from '../../api/studioContext';
import { useSliceT } from '../../i18n';
import { PROJECT_DASHBOARD_MESSAGES } from '../../i18n/projectDashboardMessages';
import { buildStudioUrl } from '../../lib/studioRouter';
import { navigate, projectWikiUrl } from './projectLinks';

// Books on an 8-unit grid. The palette is shared with Carbon's flat illustrations.
function Bookshelf() {
  return (
    <svg className="cb-bookshelf" viewBox="0 0 240 144" aria-hidden="true" focusable="false">
      <path className="shelf-shadow" d="M8 128h232v16H24z" />
      <path className="spine" d="M0 32h32v96H0z" />
      <circle className="paper" cx="16" cy="104" r="8" />
      <path className="mint" d="M8 40h16v32H8zM32 0h40v128H32z" />
      <path className="deep" d="M32 16h40v8H32zm0 16h40v8H32zm0 64h40v8H32z" />
      <path className="paper" d="M72 16h24v112H72z" />
      <path className="lilac" d="M72 24h24v24H72zm0 72h24v24H72z" />
      <g transform="translate(96 16) rotate(-15)">
        <path className="deep" d="M0 0h32v116H0z" />
        <path className="lilac" d="M0 8h32v8H0zm0 16h32v8H0z" />
        <circle className="mint" cx="16" cy="92" r="8" />
      </g>
      <path className="lilac" d="M168 96h72v32h-72a16 16 0 0 1 0-32" />
      <path className="paper" d="M168 104h72v16h-72a8 8 0 0 1 0-16" />
      <path className="spine" d="M160 64h80v32h-80z" />
      <path className="mint" d="M168 72h72v16h-72z" />
      <path className="deep" d="M200 72h16v24l-8-8-8 8z" />
      <circle className="paper" cx="192" cy="40" r="24" />
      <path className="lilac" d="M192 16a24 24 0 0 1 0 48z" />
    </svg>
  );
}

const shortcuts = [
  { section: 'threads', Icon: Forum },
  { section: 'board', Icon: Roadmap },
  { section: 'settings', Icon: Settings },
] as const;

export function ProjectShortcuts({ projectId }: { projectId: string }) {
  const t = useSliceT(PROJECT_DASHBOARD_MESSAGES);
  const { openProjectWiki, openProjectDashboard } = useStudioActions();
  return (
    <div className="cb-project-shortcuts">
      <a href={projectWikiUrl(projectId)} className="cb-project-wiki-tile"
        onClick={(event) => navigate(event, () => openProjectWiki(projectId))}>
        <span>{t('wiki')}</span>
        <ArrowUpRight size={24} aria-hidden="true" />
        <Bookshelf />
      </a>
      <div className="cb-project-actions">
        {shortcuts.map(({ section, Icon }) => (
          <a key={section} className={`cb-project-shortcut cb-project-${section}-tile`}
            href={buildStudioUrl({
              centerView: 'project', projectId, projectSection: section, threadId: null, wikiSlug: null,
              rightPanelOpen: false, rightPanelMode: 'info', fileBrowserOpen: false,
            })}
            onClick={(event) => navigate(event, () => openProjectDashboard(projectId, section))}>
            <Icon size={64} aria-hidden="true" />
            <span>{t(section)}</span>
          </a>
        ))}
      </div>
    </div>
  );
}
