import type { Identity, Project, Thread, ThreadAccessInfo } from '../types/models';
import { parseIdentityAddress } from './wakePlan';

export function sameIdentity(a?: string | null, b?: string | null): boolean {
  if (!a || !b) return false;
  if (a === b) return true;
  const pa = parseIdentityAddress(a);
  const pb = parseIdentityAddress(b);
  if (pa.uuid && pb.uuid) {
    return pa.site.toLowerCase() === pb.site.toLowerCase() && pa.uuid.toLowerCase() === pb.uuid.toLowerCase();
  }
  return pa.shortAtSite.toLowerCase() === pb.shortAtSite.toLowerCase() && pa.shortAtSite.includes('@');
}

export function isViewerSubscribed(thread: Thread, viewer: string): boolean {
  return thread.viewerSubscribed ?? thread.participants.some((p) => sameIdentity(p.address, viewer) && p.subscribed);
}

export function getSameSiteShareTargetsHelper(identities: readonly Identity[], viewerAddress: string): Identity[] {
  const parsedViewer = parseIdentityAddress(viewerAddress);
  const viewerCanonical = parsedViewer.canonical;
  const viewerSite = identities.find((id) => id.address === viewerCanonical)?.site || parsedViewer.site;
  if (!viewerSite) return [];
  return identities.filter((id) => {
    if (id.kind !== 'human') return false;
    const idSite = id.site || parseIdentityAddress(id.address).site;
    return idSite === viewerSite && id.address !== viewerCanonical && parseIdentityAddress(id.address).canonical !== viewerCanonical;
  });
}

export interface ProjectRoleInfo {
  roleLabel: 'Creator' | 'Admin' | 'Member · Talk' | 'Member · Read-only' | 'No access';
  tagType: 'blue' | 'purple' | 'teal' | 'warm-gray' | 'gray';
  canRead: boolean;
  canTalk: boolean;
  canManage: boolean;
}

export function getProjectRoleHelper(
  project: Project,
  viewerAddr: string,
  isSiteAdmin: boolean,
): ProjectRoleInfo {
  if (sameIdentity(project.creator, viewerAddr)) {
    return { roleLabel: 'Creator', tagType: 'blue', canRead: true, canTalk: true, canManage: true };
  }
  if (isSiteAdmin) {
    return { roleLabel: 'Admin', tagType: 'purple', canRead: true, canTalk: true, canManage: true };
  }
  const perm = project.members.find((m) => sameIdentity(m.address, viewerAddr))?.permission;
  if (perm === 'admin') {
    return { roleLabel: 'Admin', tagType: 'purple', canRead: true, canTalk: true, canManage: true };
  }
  if (perm === 'talk') {
    return { roleLabel: 'Member · Talk', tagType: 'teal', canRead: true, canTalk: true, canManage: false };
  }
  if (perm === 'read') {
    return { roleLabel: 'Member · Read-only', tagType: 'warm-gray', canRead: true, canTalk: false, canManage: false };
  }
  return { roleLabel: 'No access', tagType: 'gray', canRead: false, canTalk: false, canManage: false };
}

export function canViewProjectHelper(project: Project, viewerAddr: string, isSiteAdmin: boolean): boolean {
  return (
    isSiteAdmin ||
    sameIdentity(project.creator, viewerAddr) ||
    project.members.some((m) => sameIdentity(m.address, viewerAddr))
  );
}

export function canTalkInProjectHelper(project: Project, viewerAddr: string, isSiteAdmin: boolean): boolean {
  return (
    isSiteAdmin ||
    sameIdentity(project.creator, viewerAddr) ||
    project.members.some((m) => sameIdentity(m.address, viewerAddr) && (m.permission === 'talk' || m.permission === 'admin'))
  );
}

export function canManageProjectHelper(project: Project, viewerAddr: string, isSiteAdmin: boolean): boolean {
  return (
    isSiteAdmin ||
    sameIdentity(project.creator, viewerAddr) ||
    project.members.some((m) => sameIdentity(m.address, viewerAddr) && m.permission === 'admin')
  );
}

export function projectPlanOwners(project: Project, getIdentity: (address: string) => Identity | undefined): string[] {
  const members = new Set([project.creator, ...project.members.map((m) => m.address)]);
  return [...members].filter((address) => {
    const identity = getIdentity(address);
    return identity?.kind === 'human' && !identity.archived && identity.status !== 'archived';
  });
}

export function canPinProjectThreadHelper(
  thread: Thread,
  project: Project | null,
  viewerAddr: string,
  isSiteAdmin: boolean,
): boolean {
  return thread.projectId !== null && Boolean(project) && canManageProjectHelper(project!, viewerAddr, isSiteAdmin);
}

export function canDeleteProjectHelper(project: Project, viewerAddr: string, isSiteAdmin: boolean): boolean {
  return isSiteAdmin || sameIdentity(project.creator, viewerAddr);
}

export function canMoveThreadToProjectHelper(
  thread: Thread,
  sourceProject: Project | null,
  targetProject: Project | null,
  targetProjectId: string | null,
  viewerAddr: string,
  isSiteAdmin: boolean,
): boolean {
  if (thread.projectId === targetProjectId) return false;
  // Project moves require admin authority on both source thread/project and destination project.
  const canAdminSource = sourceProject
    ? canManageProjectHelper(sourceProject, viewerAddr, isSiteAdmin)
    : getThreadAccessHelper(thread, null, viewerAddr, isSiteAdmin).canAdmin;
  if (!canAdminSource) return false;
  if (targetProjectId === null) return true;
  return Boolean(targetProject) && canManageProjectHelper(targetProject!, viewerAddr, isSiteAdmin);
}

export function getThreadAccessHelper(
  thread: Thread,
  project: Project | null,
  viewerAddr: string,
  isSiteAdmin: boolean,
): ThreadAccessInfo {
  const noAccess = (p: Project | null): ThreadAccessInfo => ({
    canRead: false,
    canTalk: false,
    canAdmin: false,
    roleLabel: 'No access',
    isCreator: false,
    project: p,
  });
  const isRemote =
    thread.syncStatus === 'synced' ||
    thread.syncStatus === 'stale' ||
    thread.syncStatus === 'syncing' ||
    thread.syncStatus === 'revoked' ||
    Boolean(thread.localSiteId && thread.hostSite && thread.localSiteId.toLowerCase() !== thread.hostSite.toLowerCase());

  if (!isRemote && thread.projectId !== null) {
    if (isSiteAdmin) {
      return {
        canRead: true,
        canTalk: true,
        canAdmin: true,
        roleLabel: 'Admin',
        role: 'admin',
        isCreator: Boolean(project && sameIdentity(project.creator, viewerAddr)),
        project,
      };
    }
    if (!project) return noAccess(null);
    if (sameIdentity(project.creator, viewerAddr)) {
      return { canRead: true, canTalk: true, canAdmin: true, roleLabel: 'Creator', role: 'creator', isCreator: true, project };
    }
    const member = project.members.find((m) => sameIdentity(m.address, viewerAddr));
    if (!member) return noAccess(project);
    if (member.permission === 'admin') {
      return { canRead: true, canTalk: true, canAdmin: true, roleLabel: 'Admin', role: 'admin', isCreator: false, project };
    }
    return {
      canRead: true,
      canTalk: member.permission === 'talk',
      canAdmin: false,
      roleLabel: member.permission === 'talk' ? 'Member · Talk' : 'Member · Read-only',
      role: member.permission === 'talk' ? 'talk' : 'read',
      isCreator: false,
      project,
    };
  }
  if (!isRemote && isSiteAdmin) {
    const isCreator = sameIdentity(thread.starter, viewerAddr);
    return {
      canRead: true,
      canTalk: true,
      canAdmin: true,
      roleLabel: 'Admin',
      role: isCreator ? 'creator' : 'admin',
      isCreator,
      project: null,
    };
  }
  if (sameIdentity(thread.starter, viewerAddr)) {
    return { canRead: true, canTalk: true, canAdmin: true, roleLabel: 'Creator', role: 'creator', isCreator: true, project: null };
  }
  const part = thread.participants.find((p) => sameIdentity(p.address, viewerAddr));
  if (part) {
    const role = part.role ?? 'talk';
    const canAdmin = role === 'admin' || role === 'creator';
    const canTalk = role !== 'read';
    return {
      canRead: true,
      canTalk,
      canAdmin,
      roleLabel:
        role === 'creator'
          ? 'Creator'
          : role === 'admin'
            ? 'Admin'
            : canTalk
              ? 'Member · Talk'
              : 'Member · Read-only',
      role,
      isCreator: role === 'creator',
      project: null,
    };
  }
  // For joined/unloaded list summary rows without a full roster, use the server-provided viewerRole (R08).
  if (thread.syncStatus !== 'revoked' && thread.viewerRole) {
    const role = thread.viewerRole;
    const canAdmin = role === 'admin' || role === 'creator';
    const canTalk = role !== 'read';
    return {
      canRead: true,
      canTalk,
      canAdmin,
      roleLabel:
        role === 'creator'
          ? 'Creator'
          : role === 'admin'
            ? 'Admin'
            : canTalk
              ? 'Member · Talk'
              : 'Member · Read-only',
      role,
      isCreator: role === 'creator',
      project: null,
    };
  }
  return noAccess(null);
}
