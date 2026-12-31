import { memo, useMemo, useState, type ReactNode } from 'react';
import {
  Button, Column, Grid, InlineNotification, Search, Tab, TabList, TabPanel, TabPanels, Tabs,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { At, Attachment, Bot, Chat, Pin, PinFilled, Task, TaskApproved } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useStudioDom } from '../../api/studioDomContext';
import { FastIconButton, FastTag as Tag } from '../../components/FastCarbon';
import { useI18n, useSliceT } from '../../i18n';
import { PROJECT_DASHBOARD_MESSAGES } from '../../i18n/projectDashboardMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { formatVisibleName } from '../../lib/identityPrettifier';
import { formatLocalDate } from '../../lib/localTime';
import { isRemoteThread } from '../../lib/studioRouter';
import { UNCATEGORIZED_PROJECT_ID, isUncategorizedProjectId, type Project, type ProjectSection, type ThreadPostItem } from '../../types/models';
import { ProjectBoard } from './ProjectBoard';
import { navigate, projectThreadUrl } from './projectLinks';
import { useProjectActivity } from './useProjectActivity';
import { ProjectSettings } from './ProjectSettings';
import { ProjectTitle } from './ProjectTitle';
import { ProjectShortcuts } from './ProjectShortcuts';
import { newestFirst, postPreview, useProjectThreads, type ProjectThreadRow } from './useProjectThreads';
import '../dashboard/dashboard.scss';
import '../../styles/carbon-tabs.scss';
import './project-dashboard.scss';

const FEED_ICONS = {
  mention: At, execution: Task, spawn: Bot,
  agreement: TaskApproved, attachment: Attachment, post: Chat, running: Bot,
};

interface FeedItem {
  key: string;
  kind: keyof typeof FEED_ICONS;
  title: string;
  preview?: string;
  author?: string;
  createdAt?: string;
  href: string;
  open: () => void;
}

function ProjectFeed({ title, items, empty }: { title: string; items: FeedItem[]; empty: string }) {
  const t = useSliceT(PROJECT_DASHBOARD_MESSAGES);
  const ordered = [...items].sort((a, b) => newestFirst(a.createdAt ?? '', b.createdAt ?? ''));
  return (
    <section className="cb-project-section" aria-label={title}>
      <div className="cb-project-section-heading">
        <h2>{title}</h2>
        <span className="cb-mono-meta">{items.length}</span>
      </div>
      {!items.length ? <p className="cb-project-empty">{empty}</p> : (
        <ul className="cb-project-list" aria-label={title} tabIndex={0}>
          {ordered.map((item) => {
            const Icon = FEED_ICONS[item.kind];
            return (
              <li key={item.key}>
                <a className="cb-project-event" href={item.href} onClick={(event) => navigate(event, item.open)}>
                  <Icon size={16} aria-hidden="true" />
                  <span className="cb-project-event-text">
                    <span className="cb-project-event-line">
                      <span className="cb-project-event-kind">{t(item.kind)}</span>
                      {item.author && <span>{formatVisibleName(item.author)}</span>}
                      <span className="cb-project-source">{item.title}</span>
                      {item.createdAt && <time>{formatLocalDate(item.createdAt)}</time>}
                    </span>
                    {item.preview && <span className="cb-project-preview">{item.preview}</span>}
                  </span>
                </a>
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}

function ProjectAttention({ rows }: { rows: ProjectThreadRow[] }) {
  const t = useSliceT(PROJECT_DASHBOARD_MESSAGES);
  const { openThread } = useStudioActions();
  const items = rows.flatMap((row) => row.attention.map(({ thread, seq, kind, id, preview, author, createdAt }) => ({
    key: [thread.id, kind, id].join(':'), kind, author, createdAt, title: thread.title,
    preview: preview || (kind === 'mention' && seq ? t('mentionPost', { seq }) : ''),
    href: projectThreadUrl(thread, seq), open: () => openThread(thread.id, seq),
  })));
  return <ProjectFeed title={t('attention')} items={items} empty={t('noAttention')} />;
}

function ProjectActivity({ rows }: { rows: ProjectThreadRow[] }) {
  const t = useSliceT(PROJECT_DASHBOARD_MESSAGES);
  const { openThread } = useStudioActions();
  const items: FeedItem[] = [];
  for (const { thread } of rows) {
    const recent = thread.items.filter((item): item is ThreadPostItem => item.type === 'post' && !item.fusedIntoSeq
      && Boolean(item.body.trim() || item.attachments.length))
      .sort((a, b) => b.seq - a.seq).slice(0, 6);
    for (const post of recent) {
      items.push({
        key: thread.id + ':post:' + post.seq, title: thread.title, author: post.author,
        createdAt: post.createdAt, preview: postPreview(post),
        kind: post.fusedSourceSeqs?.length ? 'agreement' : post.attachments.length ? 'attachment' : 'post',
        href: projectThreadUrl(thread, post.seq), open: () => openThread(thread.id, post.seq),
      });
    }
    for (const run of thread.items) {
      if (run.type !== 'run' || run.status !== 'running') continue;
      items.push({
        key: thread.id + ':run:' + run.runId, title: thread.title, author: run.agent,
        createdAt: run.startedAt, kind: 'running', href: projectThreadUrl(thread),
        open: () => openThread(thread.id),
      });
    }
  }
  return <ProjectFeed title={t('developments')} items={items} empty={t('noActivity')} />;
}

function ThreadList({ rows }: { rows: ProjectThreadRow[] }) {
  const { tc } = useI18n();
  const t = useSliceT(PROJECT_DASHBOARD_MESSAGES);
  const shell = useSliceT(SHELL_MESSAGES);
  const { openThread, toggleThreadPinned } = useStudioActions();
  return (
    <ul className="cb-project-list">
      {rows.map(({ thread, running, runningAgents, unread, pending, attention, preview, latest, canPin }) => (
        <li key={thread.id} className="cb-project-thread" data-thread-status={thread.status}>
          <div className="cb-project-thread-body">
            <div className="cb-project-thread-heading">
              <span className="cb-mono-meta">#{thread.iid}</span>
              <a className="cb-thread-title-btn" href={projectThreadUrl(thread)}
                onClick={(event) => navigate(event, () => openThread(thread.id))}>{thread.title}</a>
            </div>
            {preview && (
              <p className="cb-project-preview">{latest && <strong>{formatVisibleName(latest.author)} · </strong>}{preview}</p>
            )}
            <div className="cb-project-meta">
              {thread.status === 'closed' && <IconIndicator kind="not-started" label={tc('statusClosed')} />}
              {thread.pinned && <Tag type="teal" size="sm">{shell('pinnedBadge')}</Tag>}
              {isRemoteThread(thread) && <Tag type="blue" size="sm">{thread.hostSite}</Tag>}
              {unread > 0 && <Tag type="blue" size="sm">{t('unreadCount', { count: unread })}</Tag>}
              {running > 0 && (
                <div className="cb-project-running" title={runningAgents.join(', ')}>
                  <IconIndicator kind="in-progress" label={shell('projectRunningCount', { count: running })} />
                  <span>{runningAgents.map(formatVisibleName).join(', ')}</span>
                </div>
              )}
              {pending > 0 && <IconIndicator kind="pending" label={t('pending', { count: pending })} />}
              {attention.some((a) => a.kind === 'mention') && <IconIndicator kind="informative" label={t('mention')} />}
              <time>{formatLocalDate(thread.updatedAt)}</time>
            </div>
          </div>
          {canPin && (
            <FastIconButton kind="ghost" size="sm" label={shell(thread.pinned ? 'unpinThreadBtn' : 'pinThreadBtn')}
              onClick={() => toggleThreadPinned(thread.id)}>
              {thread.pinned ? <PinFilled aria-hidden="true" /> : <Pin aria-hidden="true" />}
            </FastIconButton>
          )}
        </li>
      ))}
    </ul>
  );
}

function ProjectThreads({ rows }: { rows: ProjectThreadRow[] }) {
  const { tc } = useI18n();
  const t = useSliceT(PROJECT_DASHBOARD_MESSAGES);
  const shell = useSliceT(SHELL_MESSAGES);
  const [filter, setFilter] = useState(0);
  const [query, setQuery] = useState('');
  const search = query.trim().toLowerCase();
  const matching = rows.filter(({ thread, preview }) =>
    !search || [thread.title, '#' + thread.iid, preview].some((value) => value.toLowerCase().includes(search)));
  const open = matching.filter((row) => row.thread.status === 'open');
  const filters = [
    { name: tc('statusOpen'), rows: open, empty: shell('projectNoOpenThreads') },
    { name: t('attention'), rows: open.filter((row) => row.attention.length) },
    { name: t('running'), rows: open.filter((row) => row.running) },
    { name: t('unread'), rows: open.filter((row) => row.unread) },
    { name: tc('statusClosed'), rows: matching.filter((row) => row.thread.status === 'closed'), empty: shell('projectNoClosedThreads') },
  ];
  return (
    <div className="cb-project-browser">
      <Search size="md" labelText={t('search')} placeholder={t('search')} closeButtonLabelText={shell('sidebarClearSearch')}
        value={query} onChange={(e) => setQuery(e.target.value)} onClear={() => setQuery('')} />
      <Tabs selectedIndex={filter} onChange={({ selectedIndex }) => setFilter(selectedIndex)}>
        <TabList size="sm" aria-label={t('filters')}>
          {filters.map(({ name, rows }) => <Tab key={name}>{name} ({rows.length})</Tab>)}
        </TabList>
        <TabPanels>
          {filters.map(({ name, rows, empty }, index) => (
            <TabPanel key={name} className="cb-project-results">
              {index === filter && (rows.length
                ? <ThreadList rows={rows} />
                : <p className="cb-project-empty" role="status">{!search && empty ? empty : t('noMatches')}</p>)}
            </TabPanel>
          ))}
        </TabPanels>
      </Tabs>
    </div>
  );
}

function ProjectGroup({ children }: { children: ReactNode }) {
  return (
    <Grid fullWidth className="cb-project-grid">
      <Column sm={4} md={8} lg={16}>{children}</Column>
    </Grid>
  );
}

function ProjectWorkspace({ project }: { project: Project | null }) {
  const t = useSliceT(PROJECT_DASHBOARD_MESSAGES);
  const shell = useSliceT(SHELL_MESSAGES);
  const { getProjectRole, getVisibleThreads } = useStudioSelector((s) => ({
    getProjectRole: s.getProjectRole, getVisibleThreads: s.getVisibleThreads,
  }), shallowEqual);
  const { openProjectDashboard } = useStudioActions();
  const { registerScrollContainer } = useStudioDom();
  const section = useStudioSelector((s) => s.projectSection);
  const projectId = project?.id ?? null;
  const settings = section === 'settings' && !!project;
  const scoped = useMemo(() => settings ? [] : getVisibleThreads().filter((th) =>
    th.projectId === projectId && th.syncStatus !== 'revoked'), [getVisibleThreads, projectId, settings]);
  const { threads, activityError, retryActivity } = useProjectActivity(scoped, projectId);
  const rows = useProjectThreads(threads);
  const ordered = [...rows].sort((a, b) => Number(!!b.thread.pinned) - Number(!!a.thread.pinned)
    || newestFirst(a.thread.updatedAt, b.thread.updatedAt) || b.thread.iid - a.thread.iid);
  const open = ordered.filter((row) => row.thread.status === 'open');
  const openThreads = useMemo(() => threads.filter((th) => th.status === 'open'), [threads]);
  const role = project && getProjectRole(project);
  const title = project?.name ?? shell('sidebarDefaultFolderName');
  const canTalk = role?.canTalk ?? true;
  const tabs: { section?: ProjectSection; name: string; content: ReactNode }[] = [
    {
      name: t('overview'),
      content: (
        <div className="cb-project-overview">
          <ProjectGroup><ProjectAttention rows={open} /></ProjectGroup>
          <ProjectGroup>
            <div className="cb-project-columns">
              <ProjectActivity rows={open} />
              {project && <ProjectShortcuts projectId={project.id} />}
            </div>
          </ProjectGroup>
        </div>
      ),
    },
    { section: 'threads', name: t('threads'), content: <ProjectGroup><ProjectThreads rows={ordered} /></ProjectGroup> },
  ];
  if (project) {
    tabs.push(
      { section: 'board', name: t('board'), content: <ProjectGroup><ProjectBoard threads={openThreads} project={project} /></ProjectGroup> },
      { section: 'settings', name: t('settings'), content: <ProjectGroup><ProjectSettings project={project} /></ProjectGroup> },
    );
  }
  const tab = Math.max(0, tabs.findIndex((item) => item.section === section));

  return (
    <div ref={registerScrollContainer} className="gl-dashboard cb-project-workspace">
      <div className="cb-project-header">
        <ProjectTitle project={project} />
        {!canTalk && <InlineNotification kind="info" lowContrast hideCloseButton title={shell('projectReadOnlyNotice')} />}
        {activityError && (
          <InlineNotification kind="warning" lowContrast hideCloseButton title={t('activityError')}>
            <Button kind="ghost" size="sm" onClick={retryActivity}>{t('retry')}</Button>
          </InlineNotification>
        )}
      </div>
      <Tabs selectedIndex={tab} onChange={({ selectedIndex }) =>
        openProjectDashboard(projectId ?? UNCATEGORIZED_PROJECT_ID, tabs[selectedIndex]?.section)}>
        <TabList aria-label={title} className="cb-project-nav">
          {tabs.map(({ name }) => <Tab key={name}>{name}</Tab>)}
        </TabList>
        <TabPanels>
          {tabs.map(({ name, content }, index) => (
            <TabPanel key={name} className="cb-project-panel">{index === tab && content}</TabPanel>
          ))}
        </TabPanels>
      </Tabs>
    </div>
  );
}

export const ProjectDashboard = memo(function ProjectDashboard() {
  const { centerView, activeProjectId, getProject, canViewProject } = useStudioSelector((s) => ({
    centerView: s.centerView, activeProjectId: s.activeProjectId, getProject: s.getProject, canViewProject: s.canViewProject,
  }), shallowEqual);
  if (centerView !== 'project') return null;
  const uncategorized = isUncategorizedProjectId(activeProjectId);
  const project = uncategorized ? null : getProject(activeProjectId);
  if (!uncategorized && (!project || !canViewProject(project))) return null;
  return <ProjectWorkspace key={activeProjectId} project={project} />;
});
