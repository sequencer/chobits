import type { Project, ProjectPermission } from '../../types/models';
import { UNCATEGORIZED_PROJECT_ID } from '../../types/models';
import { formatMentionHandle } from '../../lib/identityPrettifier';
import { isRemoteThread } from '../../lib/studioRouter';
import { tStore, type StoreMessageKey } from '../../i18n/storeMessages';
import { canDeleteProjectHelper, canMoveThreadToProjectHelper, projectPlanOwners, sameIdentity } from '../studioPermissions';
import {
  deleteProjectFromStateHelper, makeEventItem, nowTime, shortHex, toggleProjectFolderCollapsedHelper,
  updateProjectStyleHelper,
} from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import { runCatch, type ReadState, type ActionServices } from './services';

const PERM_KEYS: Record<ProjectPermission, StoreMessageKey> = {
  admin: 'permAdmin',
  talk: 'permTalk',
  read: 'permRead',
};

type Dependencies = Pick<ActionServices,
  | 'connected' | 'loc' | 'handleMutationFailure' | 'navigate' | 'replaceProjectId' | 'mapThread'
  | 'syncThread' | 'withCanManageProject' | 'setProjects' | 'setThreads' | 'setWikiByProject'
  | 'setWikiDraftMode' | 'setCollapsedProjectsByViewer' | 'setUserThreadDraftsByViewer'
  | 'setNewProjectModalOpenState'
> & ReadState<
  | 'activeProjectId' | 'centerView' | 'getIdentity' | 'getProject' | 'identities' | 'isSiteAdmin' | 'projects'
  | 'projectsById' | 'threads' | 'threadsById' | 'userThreadDraftsByViewer' | 'viewer'
>;

export function createProjectActions({
  read, connected, loc, handleMutationFailure, navigate, replaceProjectId, mapThread, syncThread,
  withCanManageProject, setProjects, setThreads, setWikiByProject, setWikiDraftMode,
  setCollapsedProjectsByViewer, setUserThreadDraftsByViewer, setNewProjectModalOpenState,
}: Dependencies) {
  const syncProject = (projectId: string, srv: Project | undefined) => {
    if (srv?.id) setProjects((prev) => prev.map((p) => (p.id === projectId ? srv : p)));
  };
  const mapProject = (projectId: string, fn: (p: Project) => Project) =>
    setProjects((prev) => prev.map((p) => (p.id === projectId ? fn(p) : p)));
  const appendProjectEvent = (projectId: string, actor: string, action: string) => {
    const event = makeEventItem(actor, action);
    setThreads((prev) => prev.map((t) => t.projectId === projectId
      ? { ...t, items: [...t.items, { ...event, id: event.id + '-' + t.id }] }
      : t));
  };

  return {
    createProject(input) {
      const v = read().viewer;
      const id = `proj-${shortHex(5)}`;
      const createdAt = nowTime();
      const seen = new Set([v]);
      const currentLoc = loc();
      const members = (input.initialMembers ?? []).filter((m) => Boolean(m.address) && !seen.has(m.address) && (seen.add(m.address), true)).map((m) => ({ address: m.address, permission: m.permission, addedAt: createdAt }));
      const newProj: Project = {
        id,
        name: input.name.trim() || tStore(currentLoc, 'defaultProjectName'),
        description: input.description.trim() || tStore(currentLoc, 'defaultProjectDesc', { owner: formatMentionHandle(v) }),
        ...(input.icon ? { icon: input.icon } : {}),
        ...(input.color ? { color: input.color } : {}),
        status: 'active',
        creator: v,
        createdAt,
        members,
      };
      setProjects((p) => [newProj, ...p]);
      setWikiByProject((p) => ({
        ...p,
        [id]: [{
          slug: 'home',
          group: tStore(currentLoc, 'defaultWikiGroup'),
          title: tStore(currentLoc, 'defaultWikiTitle', { name: newProj.name }),
          body: `# ${newProj.name}\n\n${newProj.description}\n\n- ${tStore(currentLoc, 'defaultWikiAdminLabel')}：${formatMentionHandle(v)}\n`,
          updatedAt: createdAt,
          updatedBy: v,
        }],
      }));
      navigate({ type: 'navigate', view: 'project', projectId: id }); setNewProjectModalOpenState(false);
      if (connected) {
        void api.apiCreateProject({ name: newProj.name, description: newProj.description, ...(input.icon ? { icon: input.icon } : {}), ...(input.color ? { color: input.color } : {}), initialMembers: members.map((m) => ({ address: m.address, permission: m.permission })) })
          .then((res) => {
            if (!res?.project) return;
            const srv = res.project; syncProject(id, srv);
            if (res.wiki) setWikiByProject((p) => { const n = { ...p }; if (id !== srv.id) delete n[id]; n[srv.id] = res.wiki!; return n; });
            replaceProjectId(id, srv.id);
          }).catch((err) => handleMutationFailure(err));
      }
      return id;
    },
    renameProject(projectId, name) {
      const proj = withCanManageProject(projectId);
      const cleanName = name.trim();
      if (!proj || !cleanName || cleanName === proj.name) return;
      mapProject(projectId, (p) => ({ ...p, name: cleanName }));
      if (connected) {
        void api.apiUpdateProject(projectId, { name: cleanName })
          .then((srv) => syncProject(projectId, srv))
          .catch((err) => handleMutationFailure(err));
      }
    },
    updateProjectStyle(projectId, patch) {
      if (!withCanManageProject(projectId)) return;
      setProjects((prev) => updateProjectStyleHelper(prev, projectId, patch));
      if (connected) {
        void api.apiUpdateProject(projectId, patch)
          .then((srv) => syncProject(projectId, srv))
          .catch((err) => handleMutationFailure(err));
      }
    },
    deleteProject(projectId) {
      const cur = read();
      const proj = cur.projectsById.get(projectId);
      if (!proj || !canDeleteProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return;
      const next = deleteProjectFromStateHelper(cur.projects, cur.threads, cur.userThreadDraftsByViewer[cur.viewer] ?? [], projectId);
      setProjects(next.projects); setThreads(next.threads);
      setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: next.drafts }));
      setWikiByProject((p) => { const c = { ...p }; delete c[projectId]; return c; });
      if ((cur.centerView === 'project' || cur.centerView === 'project-wiki') && cur.activeProjectId === projectId) {
        setWikiDraftMode('view'); navigate({ type: 'navigate', view: 'project', projectId: UNCATEGORIZED_PROJECT_ID });
      }
      if (connected) {
        void api.apiDeleteProject(projectId).catch((err) => handleMutationFailure(err));
      }
    },
    toggleProjectFolderCollapsed(projectId) {
      const v = read().viewer;
      setCollapsedProjectsByViewer((prev) => ({ ...prev, [v]: toggleProjectFolderCollapsedHelper(prev[v] ?? {}, projectId) }));
    },
    addProjectMember(projectId, address, permission) {
      const cur = read();
      const proj = withCanManageProject(projectId);
      if (!proj || !address || sameIdentity(address, proj.creator) || !cur.identities.some((i) => sameIdentity(i.address, address))) return;
      const addedAt = nowTime();
      mapProject(projectId, (p) => ({
        ...p,
        members: p.members.some((m) => sameIdentity(m.address, address))
          ? p.members.map((m) => (sameIdentity(m.address, address) ? { ...m, permission } : m))
          : [...p.members, { address, permission, addedAt }],
      }));
      appendProjectEvent(
        projectId,
        cur.viewer,
        tStore(loc(), 'evGrantedProjectPerm', {
          target: formatMentionHandle(address),
          project: proj.name,
          permission: tStore(loc(), PERM_KEYS[permission]),
        }),
      );
      if (connected) {
        void api.apiAddProjectMember(projectId, { address, permission })
          .then((srv) => syncProject(projectId, srv))
          .catch((err) => handleMutationFailure(err));
      }
    },
    updateProjectMemberPermission(projectId, address, permission) {
      const proj = withCanManageProject(projectId);
      if (!proj || !proj.members.some((m) => sameIdentity(m.address, address))) return;
      mapProject(projectId, (p) => ({ ...p, members: p.members.map((m) => (sameIdentity(m.address, address) ? { ...m, permission } : m)) }));
      appendProjectEvent(
        projectId,
        read().viewer,
        tStore(loc(), 'evUpdatedProjectPerm', {
          target: formatMentionHandle(address),
          permission: tStore(loc(), PERM_KEYS[permission]),
        }),
      );
      if (connected) {
        void api.apiUpdateProjectMember(projectId, address, { permission })
          .then((srv) => syncProject(projectId, srv))
          .catch((err) => handleMutationFailure(err));
      }
    },
    removeProjectMember(projectId, address) {
      const proj = withCanManageProject(projectId);
      if (!proj || sameIdentity(address, proj.creator) || !proj.members.some((m) => sameIdentity(m.address, address))) return;
      mapProject(projectId, (p) => ({ ...p, members: p.members.filter((m) => !sameIdentity(m.address, address)) }));
      setThreads((prev) => prev.map((t) => t.projectId === projectId && t.plan && sameIdentity(t.plan.owner, address)
        ? { ...t, plan: { ...t.plan, owner: null } } : t));
      appendProjectEvent(
        projectId,
        read().viewer,
        tStore(loc(), 'evRemovedProjectMember', { target: formatMentionHandle(address), project: proj.name }),
      );
      if (connected) {
        void api.apiRemoveProjectMember(projectId, address).catch((err) => handleMutationFailure(err));
      }
    },
    updateProjectDescription(projectId, description) {
      if (!withCanManageProject(projectId)) return;
      const clean = description.trim();
      mapProject(projectId, (p) => ({ ...p, description: clean }));
      if (connected) {
        void api.apiUpdateProject(projectId, { description: clean }).catch((err) => handleMutationFailure(err));
      }
    },
    async updateThreadPlan(projectId, threadId, plan) {
      const project = withCanManageProject(projectId);
      const cur = read();
      const thread = cur.threadsById.get(threadId);
      if (!project || !thread || thread.projectId !== projectId || thread.status !== 'open' || isRemoteThread(thread)
        || (plan.owner !== null && !projectPlanOwners(project, cur.getIdentity).includes(plan.owner))) {
        return { error: tStore(loc(), 'planUnavailable') };
      }
      const saved = connected ? await runCatch(() => api.apiUpdateThreadPlan(projectId, threadId, plan)) : plan;
      if ('error' in saved) return saved;
      mapThread(threadId, (t) => t.projectId === projectId ? { ...t, plan: saved } : t);
      return {};
    },
    async moveThreadToProject(threadId, projectId) {
      const cur = read();
      const thread = cur.threadsById.get(threadId);
      if (!thread || thread.projectId === projectId || isRemoteThread(thread)) return {};
      const sourceProj = cur.getProject(thread.projectId);
      const nextProj = cur.getProject(projectId);
      if (!canMoveThreadToProjectHelper(thread, sourceProj, nextProj, projectId, cur.viewer, cur.isSiteAdmin)) return {};
      if (connected) {
        const result = await runCatch(() => api.apiUpdateThread(threadId, { projectId }));
        if ('error' in result) return result;
        syncThread(threadId, result);
      }
      setCollapsedProjectsByViewer((prev) => {
        const key = projectId ?? UNCATEGORIZED_PROJECT_ID;
        const map = prev[cur.viewer] ?? {};
        return map[key] ? { ...prev, [cur.viewer]: { ...map, [key]: false } } : prev;
      });
      if (!connected) {
        const event = makeEventItem(cur.viewer, nextProj
          ? tStore(loc(), 'evMovedToProject', { project: nextProj.name })
          : tStore(loc(), 'evMovedOutOfProject'));
        mapThread(threadId, (t) => ({
          ...t, projectId, plan: undefined, pinned: false, pinnedBy: undefined, pinnedAt: undefined,
          updatedAt: event.createdAt, items: [...t.items, event],
        }));
      }
      return {};
    },
  } satisfies Partial<StudioApi>;
}
