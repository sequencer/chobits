import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import type {
  ApprovalHistoryItem, Attachment, CenterViewMode, ComposerQuoteItem, Cronjob, CronjobModalState,
  Identity, IdentityPopoverState, MailGateHold, MailGatePolicy, MultiQuoteMode, NewThreadDraft,
  Project, ProjectColorKey, ProjectIconKey, ProjectPermission, ProjectWikiPage, ReplyTarget,
  ResourceShare, ResourceSharePolicy, RightPanelMode, SettingsSection,
  SiteInfo, SpawnAgentInput, StudioTeam, ThemeMode, Thread, ThreadAccessInfo, ThreadEventItem,
  ThreadPostItem, ThreadRunFrame, ThreadRunItem, ThreadTimelineItem, TimelineFilter,
  UpdateAgentInput, UserSecret, WakePlan, WorkerAccountSlot, WorkerLoginSession, WorkerResource,
  WorkspaceFile, WorkspaceGitRepo,
} from '../types/models';
import { UNCATEGORIZED_PROJECT_ID, isUncategorizedProjectId, normalizeTriggerPolicy } from '../types/models';
import { formatStructuredQuoteBlock } from '../lib/threadStream';
import * as api from './httpClient';
import type { AncestorHoldWarningDetails, StudioBootstrapResponse } from './httpClient';
import { createFrameRequests, createStreamRecovery, needsSnapshot, type StudioHello } from './streamRecovery';
import { contiguousFrameSeq, isStaleRunUpdate, mergeRunFrames, needsRunFrames } from './runStream';
import { parseFileLink } from '../files/paths';
import {
  canonicalizeMentionsForWire, formatMentionHandle, prettifyComposerText, replaceAgentMentionHandles,
} from '../lib/identityPrettifier';
import { expandSecretMagicTokensForWire, recordMintedSecretLeases } from '../lib/secretLeaseTokens';
import { buildStudioUrl, parseStudioLocation, resolveThreadFromRef } from '../lib/studioRouter';
import { isMobileViewport } from '../lib/panelSizing';
import { StudioContext, StudioStoreContext } from './studioContext';
import type {
  MailGateDecisionResult, StudioApi, StudioAuthState, StudioContextValue, StudioSelectorStore,
} from './studioContext';
import { computeWakePlan, extractMentions, parseIdentityAddress } from './wakePlan';
import { useOptionalI18n } from '../i18n';

const nowTime = () => new Date().toISOString();
const errMessage = (err: unknown, fallback?: string) => (err instanceof Error ? err.message : fallback ?? String(err));
const defaultRightPanelOpen = () => !(typeof window !== 'undefined' && isMobileViewport(window.innerWidth));
const useIsomorphicLayoutEffect = typeof window !== 'undefined' ? useLayoutEffect : useEffect;
const EMPTY_MAIL_GATE_POLICY: MailGatePolicy = { pausedSenders: {}, inboundHoldTargets: {} };
const EMPTY_HOLDS: MailGateHold[] = [];
const DELIVERY_STAGE_RANK: Record<NonNullable<ThreadRunItem['deliveryStage']>, number> = {
  queued: 1, claimed: 2, running: 3, reconciling: 4,
};
const EXPIRY_DAYS: Partial<Record<ResourceSharePolicy, number>> = { '1d': 1, '1w': 7, '1m': 30, '3m': 90, '1y': 365 };
const PERM_ZH: Record<ProjectPermission, string> = { admin: '管理员', talk: '可发言', read: '只读' };

function upsertById<T extends { id: string }>(list: readonly T[], item: T, prepend = false): T[] {
  const idx = list.findIndex((x) => x.id === item.id);
  if (idx === -1) return prepend ? [item, ...list] : [...list, item];
  const next = list.slice();
  next[idx] = item;
  return next;
}

function sameIdentity(a?: string | null, b?: string | null): boolean {
  if (!a || !b) return false;
  if (a === b) return true;
  const pa = parseIdentityAddress(a);
  const pb = parseIdentityAddress(b);
  if (pa.uuid && pb.uuid) {
    return pa.site.toLowerCase() === pb.site.toLowerCase() && pa.uuid.toLowerCase() === pb.uuid.toLowerCase();
  }
  return pa.shortAtSite.toLowerCase() === pb.shortAtSite.toLowerCase() && pa.shortAtSite.includes('@');
}

function isAncestorHoldWarningDetails(details: unknown): details is AncestorHoldWarningDetails {
  if (!details || typeof details !== 'object') return false;
  const d = details as Partial<AncestorHoldWarningDetails>;
  return (d.code === 'unapproved_ancestor_holds' || d.code === 'rejected_ancestor_holds') && Array.isArray(d.ancestor_holds);
}

export function mergeThreadPreservingLiveRuns(prevThread: Thread | undefined, nextThread: Thread): Thread {
  if (!prevThread) return nextThread;
  const prevRunsById = new Map<string, ThreadRunItem>();
  for (const item of prevThread.items) if (item.type === 'run') prevRunsById.set(item.runId, item);
  if (prevRunsById.size === 0) return nextThread;

  let changed = false;
  const mergedItems = nextThread.items.map((item) => {
    if (item.type !== 'run') return item;
    const prevRun = prevRunsById.get(item.runId);
    if (!prevRun) return item;
    if (isStaleRunUpdate(prevRun, item)) { changed = true; return prevRun; }
    if (item.attemptId && prevRun.attemptId && item.attemptId !== prevRun.attemptId) return item;

    const mergedRawFrames = item.rawFrames?.length ? item.rawFrames : prevRun.rawFrames;
    const mergedLastFrameSeq = Math.max(item.lastFrameSeq ?? 0, prevRun.lastFrameSeq ?? 0);
    const preserveLiveEvents = item.status === 'running' && prevRun.status === 'running' && item.events.length === 0 && prevRun.events.length > 0;
    const mergedEvents = preserveLiveEvents ? prevRun.events : item.events;
    const mergedStreamPreview = item.streamPreview !== undefined ? item.streamPreview : preserveLiveEvents ? prevRun.streamPreview : undefined;
    const mergedUsage = item.usage ?? prevRun.usage;

    let mergedStage = item.deliveryStage;
    let preservedStaleMetadata = false;
    if (item.status === 'running' && prevRun.status === 'running') {
      const nextRank = item.deliveryStage ? DELIVERY_STAGE_RANK[item.deliveryStage] : 0;
      const prevRank = prevRun.deliveryStage ? DELIVERY_STAGE_RANK[prevRun.deliveryStage] : 0;
      if (prevRun.deliveryStage && prevRank > nextRank && !(prevRun.deliveryStage === 'reconciling' && item.deliveryStage === 'running')) {
        mergedStage = prevRun.deliveryStage;
        preservedStaleMetadata = true;
      }
      if (mergedRawFrames?.length && (mergedStage === 'queued' || mergedStage === 'claimed' || !mergedStage)) {
        mergedStage = 'running';
      }
    }

    if (
      mergedRawFrames === item.rawFrames && mergedLastFrameSeq === (item.lastFrameSeq ?? 0) &&
      mergedEvents === item.events && mergedStreamPreview === item.streamPreview &&
      mergedUsage === item.usage &&
      mergedStage === item.deliveryStage && !preservedStaleMetadata
    ) return item;

    changed = true;
    const mergedCheckpoint = Math.max(item.lastCheckpointSeq ?? 0, prevRun.lastCheckpointSeq ?? 0);
    return {
      ...item, deliveryStage: mergedStage, attemptId: item.attemptId ?? prevRun.attemptId,
      turnStatus: preservedStaleMetadata && prevRun.turnStatus ? prevRun.turnStatus : item.turnStatus,
      attemptStatus: preservedStaleMetadata && prevRun.attemptStatus ? prevRun.attemptStatus : item.attemptStatus,
      workerId: item.workerId ?? prevRun.workerId, harness: item.harness ?? prevRun.harness, sessionId: item.sessionId ?? prevRun.sessionId,
      lastCheckpointSeq: mergedCheckpoint > 0 ? mergedCheckpoint : item.lastCheckpointSeq, claimedAt: item.claimedAt ?? prevRun.claimedAt,
      leaseExpiresAt: preservedStaleMetadata && prevRun.leaseExpiresAt ? prevRun.leaseExpiresAt : item.leaseExpiresAt,
      streamPreview: mergedStreamPreview, events: mergedEvents, rawFrames: mergedRawFrames,
      lastFrameSeq: mergedLastFrameSeq > 0 ? mergedLastFrameSeq : item.lastFrameSeq,
      usage: mergedUsage,
    };
  });
  return changed ? { ...nextThread, items: mergedItems } : nextThread;
}

const computeExpiryIso = (policy: ResourceSharePolicy) => {
  const days = EXPIRY_DAYS[policy] ?? 0;
  return days > 0 ? new Date(Date.now() + days * 86_400_000).toISOString() : undefined;
};

function shortHex(len = 6): string {
  const chars = '0123456789abcdef';
  let out = '';
  for (let i = 0; i < len; i++) out += chars[Math.floor(Math.random() * 16)] ?? '0';
  return out;
}

function deriveThreadTitle(prompt: string): string {
  const firstLine = prompt.split(/\r?\n/).map((l) => l.trim()).find((l) => l.length > 0) ?? '';
  if (!firstLine) return '新建话题';
  const stripped = firstLine.replace(/^(?:@[A-Za-z0-9._-]+(?:~[A-Za-z0-9._-]+)?(?:@[A-Za-z0-9._-]+(?:~[A-Za-z0-9._-]+)?)?[\s,:;-]*)+/, '').trim() || firstLine;
  const capped = stripped.slice(0, 68).trim();
  return capped ? capped.charAt(0).toUpperCase() + capped.slice(1) : '新建话题';
}

function getMaxSeq(items: ThreadTimelineItem[]): number {
  let max = 0;
  for (const item of items) if (item.type === 'post' && item.seq > max) max = item.seq;
  return max;
}

const makeEventItem = (actor: string, action: string, detail?: string): ThreadEventItem => ({
  type: 'event', id: `ev-${shortHex(6)}`, createdAt: nowTime(), actor, action, detail,
});

function markPostsReadForViewer(items: ThreadTimelineItem[], viewerAddr: string): ThreadTimelineItem[] {
  let changed = false;
  const next = items.map((item) => {
    if (item.type !== 'post' || !item.unreadFor?.includes(viewerAddr)) return item;
    changed = true;
    return { ...item, unreadFor: item.unreadFor.filter((addr) => addr !== viewerAddr) };
  });
  return changed ? next : items;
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

export function canViewProjectHelper(project: Project, viewerAddr: string, isSiteAdmin = false): boolean { return isSiteAdmin || sameIdentity(project.creator, viewerAddr) || project.members.some((m) => sameIdentity(m.address, viewerAddr)); }
export function canManageProjectHelper(project: Project, viewerAddr: string, isSiteAdmin = false): boolean { return isSiteAdmin || sameIdentity(project.creator, viewerAddr) || project.members.some((m) => sameIdentity(m.address, viewerAddr) && m.permission === 'admin'); }
export function canPinProjectThreadHelper(thread: Thread, project: Project | null, viewerAddr: string, isSiteAdmin = false): boolean { return thread.projectId !== null && Boolean(project) && canManageProjectHelper(project!, viewerAddr, isSiteAdmin); }
export function isThreadUserPinnedHelper(userPinnedByViewer: Record<string, readonly string[]>, viewerAddr: string, threadId: string): boolean { return Boolean(userPinnedByViewer[viewerAddr]?.includes(threadId)); }
export function toggleUserPinnedListHelper(currentIds: readonly string[], threadId: string): string[] { return currentIds.includes(threadId) ? currentIds.filter((id) => id !== threadId) : [threadId, ...currentIds]; }
export function canDeleteProjectHelper(project: Project, viewerAddr: string, isSiteAdmin = false): boolean { return isSiteAdmin || sameIdentity(project.creator, viewerAddr); }
const canTalkInProject = (project: Project, viewerAddr: string, isSiteAdmin = false) => isSiteAdmin || sameIdentity(project.creator, viewerAddr) || project.members.some((m) => sameIdentity(m.address, viewerAddr) && (m.permission === 'talk' || m.permission === 'admin'));
export function canMoveThreadToProjectHelper(thread: Thread, sourceProject: Project | null, targetProject: Project | null, targetProjectId: string | null, viewerAddr: string, isSiteAdmin = false): boolean {
  if (thread.projectId === targetProjectId || !getThreadAccessHelper(thread, sourceProject, viewerAddr, isSiteAdmin).canTalk) return false;
  return targetProjectId === null ? true : Boolean(targetProject) && canTalkInProject(targetProject!, viewerAddr, isSiteAdmin);
}
export function toggleProjectFolderCollapsedHelper(current: Record<string, boolean>, projectId: string): Record<string, boolean> { return { ...current, [projectId]: !current[projectId] }; }
export function updateProjectStyleHelper(projects: readonly Project[], projectId: string, patch: { icon?: ProjectIconKey; color?: ProjectColorKey | null }): Project[] {
  return projects.map((p) => (p.id !== projectId ? p : { ...p, icon: patch.icon !== undefined ? patch.icon : p.icon, color: patch.color === undefined ? p.color : patch.color === null ? undefined : patch.color }));
}
export function deleteProjectFromStateHelper(projects: readonly Project[], threads: readonly Thread[], drafts: readonly NewThreadDraft[], projectId: string): { projects: Project[]; threads: Thread[]; drafts: NewThreadDraft[] } {
  return {
    projects: projects.filter((p) => p.id !== projectId),
    threads: threads.map((t) => (t.projectId === projectId ? { ...t, projectId: null, pinned: false, pinnedAt: undefined, pinnedBy: undefined } : t)),
    drafts: drafts.map((d) => (d.projectId === projectId ? { ...d, projectId: null } : d)),
  };
}
export function upsertThreadDraftHelper(_current: readonly NewThreadDraft[], draft: NewThreadDraft): NewThreadDraft[] { return [draft]; }
export function deleteThreadDraftHelper(_current: readonly NewThreadDraft[], _draftId?: string): NewThreadDraft[] { return []; }

export function getThreadAccessHelper(thread: Thread, project: Project | null, viewerAddr: string, isSiteAdmin = false): ThreadAccessInfo {
  const noAccess = (p: Project | null): ThreadAccessInfo => ({ canRead: false, canTalk: false, roleLabel: 'No access', isCreator: false, project: p });
  if (thread.projectId !== null) {
    if (isSiteAdmin) return { canRead: true, canTalk: true, roleLabel: 'Admin', isCreator: Boolean(project && sameIdentity(project.creator, viewerAddr)), project };
    if (!project) return noAccess(null);
    if (sameIdentity(project.creator, viewerAddr)) return { canRead: true, canTalk: true, roleLabel: 'Creator', isCreator: true, project };
    const member = project.members.find((m) => sameIdentity(m.address, viewerAddr));
    if (!member) return noAccess(project);
    if (member.permission === 'admin') return { canRead: true, canTalk: true, roleLabel: 'Admin', isCreator: false, project };
    return { canRead: true, canTalk: member.permission === 'talk', roleLabel: member.permission === 'talk' ? 'Member · Talk' : 'Member · Read-only', isCreator: false, project };
  }
  if (isSiteAdmin) return { canRead: true, canTalk: true, roleLabel: 'Admin', isCreator: sameIdentity(thread.starter, viewerAddr), project: null };
  if (sameIdentity(thread.starter, viewerAddr)) return { canRead: true, canTalk: true, roleLabel: 'Creator', isCreator: true, project: null };
  const part = thread.participants.find((p) => sameIdentity(p.address, viewerAddr));
  if (part) {
    const canTalk = (part.triggerPolicy as string | undefined) !== 'read';
    return { canRead: true, canTalk, roleLabel: canTalk ? 'Member · Talk' : 'Member · Read-only', isCreator: false, project: null };
  }
  return noAccess(null);
}

export function getThreadWorkspaceSlugHelper(thread: Thread): string { return thread.id.replace(/@/g, '_at_').replace(/[^A-Za-z0-9._-]/g, '_'); }
export function buildCreateThreadWirePayloadHelper(input: { title: string; prompt: string; projectId: string | null; summaryAgent: string | null; spawnAgent?: SpawnAgentInput }, identities: readonly Identity[]) {
  return { ...input, prompt: expandSecretMagicTokensForWire(canonicalizeMentionsForWire(input.prompt, identities)) };
}
export function buildCreatePostWirePayloadHelper(input: { body: string; inReplyTo: number | null; attachments: Attachment[]; skippedTargets: string[] }, identities: readonly Identity[]) {
  return { ...input, body: expandSecretMagicTokensForWire(canonicalizeMentionsForWire(input.body, identities)) };
}

export function resolveSelectedRunHelper(thread: Thread, selectedRunId?: string | null): ThreadRunItem | null {
  const runs = thread.items.filter((item): item is ThreadRunItem => item.type === 'run');
  if (runs.length === 0) return null;
  if (selectedRunId) {
    const matched = runs.find((run) => run.runId === selectedRunId || run.id === selectedRunId);
    if (matched) return matched;
  }
  for (let i = runs.length - 1; i >= 0; i -= 1) if (runs[i]?.status === 'running') return runs[i]!;
  return runs[runs.length - 1] ?? null;
}

const validateAgentName = (rawName: string, site: string, identities: readonly Identity[], excludeAddress?: string): string | null => {
  if (!rawName) return null;
  if (!/^[A-Za-z0-9._-]+$/.test(rawName)) return '名称只能包含字母、数字、点、下划线或连字符';
  const lower = rawName.toLowerCase();
  const duplicate = identities.some(
    (id) => id.address !== excludeAddress && id.site === site && parseIdentityAddress(id.address).name.toLowerCase() === lower,
  );
  return duplicate ? `站点 ${site} 上已存在同名身份 "${rawName}"（含已归档智能体）` : null;
};

export interface StudioProviderProps {
  children: ReactNode;
  initialBootstrap?: Partial<StudioBootstrapResponse>;
}

export function StudioProvider({ children, initialBootstrap }: StudioProviderProps) {
  const i18n = useOptionalI18n();
  const i18nRef = useRef(i18n);
  i18nRef.current = i18n;
  const usingInitialBootstrapRef = useRef(Boolean(initialBootstrap));
  const reconnectRetryRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const reconnectAttemptRef = useRef(0);
  const initialRoute = useMemo(() => parseStudioLocation(typeof window !== 'undefined' ? window.location : null), []);
  const initialRouteRef = useRef(initialRoute);
  const resolvedInitialThreadId = useMemo(() => {
    if (!initialRoute.threadRef) return initialBootstrap?.threads?.[0]?.id ?? '';
    return initialBootstrap?.threads
      ? (resolveThreadFromRef(initialBootstrap.threads, initialRoute.threadRef)?.id ?? initialRoute.threadRef)
      : initialRoute.threadRef;
  }, [initialBootstrap?.threads, initialRoute]);

  const [bootstrapSettled, setBootstrapSettled] = useState(() => typeof window === 'undefined');
  const [backendConnected, setBackendConnected] = useState(false);
  const [streamReconnecting, setStreamReconnecting] = useState(false);
  const backendConnectedRef = useRef(false);
  const [peeringEnabled, setPeeringEnabled] = useState(() => Boolean(initialBootstrap?.peeringEnabled));
  const [authState, setAuthState] = useState<StudioAuthState>({ kind: 'ok' });
  const [sessionEpoch, setSessionEpoch] = useState(0);
  const [isSiteAdmin, setIsSiteAdmin] = useState(() => Boolean(initialBootstrap?.isSiteAdmin));
  const [resourceShares, setResourceShares] = useState<ResourceShare[]>(() => initialBootstrap?.resourceShares ?? []);
  const [approvalHistory, setApprovalHistory] = useState<ApprovalHistoryItem[]>(() => initialBootstrap?.approvalHistory ?? []);
  const [workerResources, setWorkerResources] = useState<WorkerResource[]>(() => initialBootstrap?.workerResources ?? []);
  const [workerAccounts, setWorkerAccounts] = useState<WorkerAccountSlot[]>(() => initialBootstrap?.workerAccounts ?? []);
  const [teams, setTeams] = useState<StudioTeam[]>(() => initialBootstrap?.teams ?? []);
  const [cronjobs, setCronjobs] = useState<Cronjob[]>(() => initialBootstrap?.cronjobs ?? []);
  const [cronjobModalState, setCronjobModalState] = useState<CronjobModalState>({ open: false });
  const [secrets, setSecrets] = useState<UserSecret[]>(() => initialBootstrap?.secrets ?? []);
  const loginUpdateListenersRef = useRef<Set<(session: WorkerLoginSession) => void>>(new Set());

  const [theme, setThemeState] = useState<ThemeMode>('light');
  const [viewer, setViewerState] = useState(() => initialBootstrap?.viewer ?? '');
  const [sites, setSites] = useState<SiteInfo[]>(() => initialBootstrap?.sites ?? []);
  const [identities, setIdentities] = useState<Identity[]>(() => initialBootstrap?.identities ?? []);
  const [projects, setProjects] = useState<Project[]>(() => initialBootstrap?.projects ?? []);
  const [threads, setThreads] = useState<Thread[]>(() => initialBootstrap?.threads ?? []);

  const [centerView, setCenterView] = useState<CenterViewMode>(initialRoute.centerView);
  const [settingsSection, setSettingsSection] = useState<SettingsSection>(() => initialRoute.settingsSection ?? 'general');
  const [activeProjectId, setActiveProjectId] = useState<string | null>(initialRoute.projectId);
  const [activeThreadId, setActiveThreadId] = useState(resolvedInitialThreadId);
  const [scrollTargetSeq, setScrollTargetSeq] = useState<{ seq: number; nonce: number } | null>(() =>
    initialRoute.postSeq !== undefined ? { seq: initialRoute.postSeq, nonce: 1 } : null,
  );
  const [threadFocusSeq, setThreadFocusSeqState] = useState<number | null>(() => initialRoute.focusSeq ?? null);

  const sidebarSearchRef = useRef('');
  const sidebarSearch = sidebarSearchRef.current;
  const setSidebarSearchState = useCallback((next: string) => {
    if (sidebarSearchRef.current === next) return;
    sidebarSearchRef.current = next;
    const store = selectorStoreRef.current;
    if (store) {
      store.snapshot = { ...store.snapshot, sidebarSearch: next };
      for (const listener of store.channels.search) listener();
    }
  }, []);
  const [timelineFilter, setTimelineFilterState] = useState<TimelineFilter>('conversation');
  const [rightPanelOpen, setRightPanelOpen] = useState(initialRoute.rightPanelOpen ?? defaultRightPanelOpen());
  const [rightPanelMode, setRightPanelMode] = useState<RightPanelMode>(initialRoute.rightPanelMode ?? 'info');
  const [fileBrowserOpen, setFileBrowserOpenState] = useState(initialRoute.fileBrowserOpen ?? false);
  const [selectedRunIdByThread, setSelectedRunIdByThread] = useState<Record<string, string | null>>({});

  const [openTabsByThread, setOpenTabsByThread] = useState<Record<string, string[]>>(() =>
    initialRoute.editorFile && resolvedInitialThreadId ? { [resolvedInitialThreadId]: [initialRoute.editorFile] } : {},
  );
  const [previewTabByThread, setPreviewTabByThread] = useState<Record<string, string | null>>({});
  const [activeFileByThread, setActiveFileByThread] = useState<Record<string, string | null>>(() =>
    initialRoute.editorFile && resolvedInitialThreadId ? { [resolvedInitialThreadId]: initialRoute.editorFile } : {},
  );
  const [filesByThread, setFilesByThread] = useState<Record<string, WorkspaceFile[]>>(() => initialBootstrap?.filesByThread ?? {});
  const [foldersByThread, setFoldersByThread] = useState<Record<string, string[]>>(() => initialBootstrap?.foldersByThread ?? {});
  const [gitByThread, setGitByThread] = useState<Record<string, WorkspaceGitRepo>>(() => initialBootstrap?.gitByThread ?? {});
  const [compareFileByThread, setCompareFileByThread] = useState<Record<string, Record<string, boolean>>>({});
  const [languageOverridesByThread, setLanguageOverridesByThread] = useState<Record<string, Record<string, string | undefined>>>({});
  const [markdownPreviewByThread, setMarkdownPreviewByThread] = useState<Record<string, Record<string, boolean>>>({});
  const [revealFileRequest, setRevealFileRequest] = useState<{ threadId: string; path: string; nonce: number } | null>(null);
  const [editorWordWrap, setEditorWordWrapState] = useState(false);
  const [compareSideBySide, setCompareSideBySideState] = useState(true);

  const selectorStoreRef = useRef<(StudioSelectorStore & {
    snapshot: StudioContextValue;
    listeners: Set<() => void>;
    channels: { draft: Set<() => void>; search: Set<() => void> };
  }) | null>(null);
  const composerDraftByThreadRef = useRef<Record<string, string>>({});
  const composerDraftByThread = composerDraftByThreadRef.current;
  const setComposerDraftByThread = useCallback(
    (updater: Record<string, string> | ((prev: Record<string, string>) => Record<string, string>)) => {
      const prev = composerDraftByThreadRef.current;
      const next = typeof updater === 'function' ? updater(prev) : updater;
      if (next === prev) return;
      composerDraftByThreadRef.current = next;
      latestRef.current.composerDraftByThread = next;
      const store = selectorStoreRef.current;
      if (store) {
        store.snapshot = { ...store.snapshot, composerDraftByThread: next };
        for (const listener of store.channels.draft) listener();
      }
    },
    [],
  );
  const [composerAttachmentsByThread, setComposerAttachmentsByThread] = useState<Record<string, Attachment[]>>({});
  const [replyTargetByThread, setReplyTargetByThread] = useState<Record<string, ReplyTarget | null>>({});
  const [composerQuotesByThread, setComposerQuotesByThread] = useState<Record<string, ComposerQuoteItem[]>>({});
  const [composerQuoteModeByThread, setComposerQuoteModeByThread] = useState<Record<string, MultiQuoteMode>>({});
  const [skippedWakeByThread, setSkippedWakeByThread] = useState<Record<string, Record<string, boolean>>>({});
  const [wikiByProject, setWikiByProject] = useState<Record<string, ProjectWikiPage[]>>(() => initialBootstrap?.wikiByProject ?? {});
  const [activeWikiSlugByProject, setActiveWikiSlugByProject] = useState<Record<string, string>>(() =>
    initialRoute.projectId && initialRoute.wikiSlug ? { [initialRoute.projectId]: initialRoute.wikiSlug } : {},
  );
  const [wikiDraftMode, setWikiDraftMode] = useState<'view' | 'edit' | 'new'>('view');
  const [wikiDraftGroup, setWikiDraftGroup] = useState('');
  const [wikiDraftTitle, setWikiDraftTitle] = useState('');
  const [wikiDraftBody, setWikiDraftBody] = useState('');
  const [userPinnedByViewer, setUserPinnedByViewer] = useState<Record<string, string[]>>(() => initialBootstrap?.userPinnedByViewer ?? {});
  const [userArchivedByViewer, setUserArchivedByViewer] = useState<Record<string, string[]>>({});
  const [archivedThreadsOpen, setArchivedThreadsOpenState] = useState(false);
  const [collapsedProjectsByViewer, setCollapsedProjectsByViewer] = useState<Record<string, Record<string, boolean>>>({});
  const [userThreadDraftsByViewer, setUserThreadDraftsByViewer] = useState<Record<string, NewThreadDraft[]>>(() => {
    const raw = initialBootstrap?.userThreadDraftsByViewer ?? {};
    const clamped: Record<string, NewThreadDraft[]> = {};
    for (const [k, list] of Object.entries(raw)) clamped[k] = list.slice(0, 1);
    return clamped;
  });
  const [mailHolds, setMailHolds] = useState<MailGateHold[]>(() => initialBootstrap?.mailHolds ?? []);
  const [mailGatePolicy, setMailGatePolicy] = useState<MailGatePolicy>(() => initialBootstrap?.mailGatePolicy ?? EMPTY_MAIL_GATE_POLICY);
  const [identityPopover, setIdentityPopoverState] = useState<IdentityPopoverState>(null);
  const [directoryOpen, setDirectoryOpenState] = useState(false);
  const [newThreadModalOpen, setNewThreadModalOpen] = useState(false);
  const [newThreadDefaultProjectId, setNewThreadDefaultProjectId] = useState<string | null>(null);
  const [spawnAgentModalOpen, setSpawnAgentModalOpen] = useState(false);
  const [spawnAgentOriginThreadId, setSpawnAgentOriginThreadId] = useState<string | null>(null);
  const [lastAgentRename, setLastAgentRename] = useState<{ fromAddress: string; toAddress: string; seq: number } | null>(null);
  const [newProjectModalOpen, setNewProjectModalOpenState] = useState(false);

  const frameRequests = useMemo(createFrameRequests, []);
  useEffect(() => () => frameRequests.clear(), [frameRequests, sessionEpoch]);

  const scrollNonceRef = useRef(initialRoute.postSeq !== undefined ? 1 : 0);
  const loadedWorkspacesRef = useRef<Set<string>>(new Set());
  const pendingArchiveOpsRef = useRef(0);
  const optimisticSwapRef = useRef(false);
  const skipNextHistoryWriteRef = useRef(false);
  const hasSyncedInitialUrlRef = useRef(false);
  const userNavigatedRef = useRef(false);
  const lastWrittenPathRef = useRef(typeof window !== 'undefined' ? window.location.pathname : '/');
  const lastWrittenFocusRef = useRef<number | null>(initialRoute.focusSeq ?? null);
  const replaceNextFocusRef = useRef(false);

  // O(1) indexed maps
  const identityIndex = useMemo(() => {
    const exact = new Map<string, Identity>(), siteUuid = new Map<string, Identity>(), shortAtSite = new Map<string, Identity>();
    for (const id of identities) {
      exact.set(id.address, id);
      const p = parseIdentityAddress(id.address);
      if (p.uuid && p.site) { const k = `${p.site.toLowerCase()}::${p.uuid.toLowerCase()}`; if (!siteUuid.has(k)) siteUuid.set(k, id); }
      if (p.site) { const k = p.shortAtSite.toLowerCase(); if (!shortAtSite.has(k)) shortAtSite.set(k, id); }
    }
    return { exact, siteUuid, shortAtSite };
  }, [identities]);

  const projectsById = useMemo(() => new Map(projects.map((p) => [p.id, p])), [projects]);
  const threadsById = useMemo(() => new Map(threads.map((t) => [t.id, t])), [threads]);

  const pendingHoldsIndex = useMemo(() => {
    const byThread = new Map<string, MailGateHold[]>(), pending: MailGateHold[] = [];
    for (const h of mailHolds) {
      if (h.status !== 'pending') continue;
      pending.push(h);
      if (h.threadId) { const list = byThread.get(h.threadId); if (list) list.push(h); else byThread.set(h.threadId, [h]); }
    }
    return { byThread, pending };
  }, [mailHolds]);

  const derivedCache = useMemo(() => ({
    visibleProjects: null as Project[] | null, visibleThreads: null as Thread[] | null,
    visiblePendingHolds: new Map<string, { hold: MailGateHold; thread: Thread }[]>(),
    unreadByKey: new Map<string, number>(),
    unhandledMentions: new Map<string, { thread: Thread; post: ThreadPostItem }[]>(),
    subscribedUpdates: new Map<string, { thread: Thread; unreadCount: number }[]>(),
    actionableCount: new Map<string, number>(),
  }), [isSiteAdmin, pendingHoldsIndex, projects, projectsById, threads, threadsById, viewer]);

  const getIdentity = useCallback((address: string): Identity | undefined => {
    const exactRaw = identityIndex.exact.get(address);
    if (exactRaw) return exactRaw;
    const clean = address.charCodeAt(0) === 64 ? address.replace(/^@+/, '') : address;
    const exact = identityIndex.exact.get(clean);
    if (exact) return exact;
    const parsed = parseIdentityAddress(clean);
    if (parsed.uuid && parsed.site) {
      const byUid = identityIndex.siteUuid.get(`${parsed.site.toLowerCase()}::${parsed.uuid.toLowerCase()}`);
      if (byUid) return byUid;
    }
    return parsed.site ? identityIndex.shortAtSite.get(parsed.shortAtSite.toLowerCase()) : undefined;
  }, [identityIndex]);

  const getProject = useCallback((projectId: string | null): Project | null => (projectId ? (projectsById.get(projectId) ?? null) : null), [projectsById]);
  const getThreadAccess = useCallback((thread: Thread, viewerAddr?: string): ThreadAccessInfo => getThreadAccessHelper(thread, thread.projectId ? (projectsById.get(thread.projectId) ?? null) : null, viewerAddr ?? viewer, isSiteAdmin), [isSiteAdmin, projectsById, viewer]);
  const canViewProject = useCallback((project: Project, viewerAddr?: string) => canViewProjectHelper(project, viewerAddr ?? viewer, isSiteAdmin), [isSiteAdmin, viewer]);
  const canManageProject = useCallback((project: Project, viewerAddr?: string) => canManageProjectHelper(project, viewerAddr ?? viewer, isSiteAdmin), [isSiteAdmin, viewer]);
  const canDeleteProject = useCallback((project: Project, viewerAddr?: string) => canDeleteProjectHelper(project, viewerAddr ?? viewer, isSiteAdmin), [isSiteAdmin, viewer]);
  const canMoveThreadToProject = useCallback((thread: Thread, targetProjectId: string | null, viewerAddr?: string) => canMoveThreadToProjectHelper(thread, getProject(thread.projectId), getProject(targetProjectId), targetProjectId, viewerAddr ?? viewer, isSiteAdmin), [getProject, isSiteAdmin, viewer]);
  const canPinThread = useCallback((thread: Thread, viewerAddr?: string) => canPinProjectThreadHelper(thread, getProject(thread.projectId), viewerAddr ?? viewer, isSiteAdmin), [getProject, isSiteAdmin, viewer]);
  const isThreadUserPinned = useCallback((threadId: string, viewerAddr?: string) => isThreadUserPinnedHelper(userPinnedByViewer, viewerAddr ?? viewer, threadId), [userPinnedByViewer, viewer]);
  const isThreadUserArchived = useCallback((threadId: string, viewerAddr?: string) => (userArchivedByViewer[viewerAddr ?? viewer] ?? []).includes(threadId), [userArchivedByViewer, viewer]);
  const getPendingMailHoldsForThread = useCallback((threadId: string) => pendingHoldsIndex.byThread.get(threadId) ?? EMPTY_HOLDS, [pendingHoldsIndex]);

  const getVisiblePendingMailHolds = useCallback((viewerAddr?: string) => {
    const target = viewerAddr ?? viewer;
    const cached = derivedCache.visiblePendingHolds.get(target);
    if (cached) return cached;
    const out: { hold: MailGateHold; thread: Thread }[] = [];
    for (const hold of pendingHoldsIndex.pending) {
      const thread = hold.threadId ? threadsById.get(hold.threadId) : undefined;
      if (thread && getThreadAccessHelper(thread, thread.projectId ? (projectsById.get(thread.projectId) ?? null) : null, target, isSiteAdmin).canRead) out.push({ hold, thread });
    }
    derivedCache.visiblePendingHolds.set(target, out);
    return out;
  }, [derivedCache, isSiteAdmin, pendingHoldsIndex, projectsById, threadsById, viewer]);

  const getVisibleProjects = useCallback(() => (derivedCache.visibleProjects ??= projects.filter((p) => canViewProjectHelper(p, viewer, isSiteAdmin))), [derivedCache, isSiteAdmin, projects, viewer]);
  const getVisibleThreads = useCallback(() => (derivedCache.visibleThreads ??= threads.filter((t) => getThreadAccessHelper(t, t.projectId ? (projectsById.get(t.projectId) ?? null) : null, viewer, isSiteAdmin).canRead)), [derivedCache, isSiteAdmin, projectsById, threads, viewer]);

  const getUnreadCountForThread = useCallback((thread: Thread, viewerAddr?: string) => {
    const target = viewerAddr ?? viewer, key = `${thread.id}\0${target}`;
    const cached = derivedCache.unreadByKey.get(key);
    if (cached !== undefined) return cached;
    if (!getThreadAccessHelper(thread, thread.projectId ? (projectsById.get(thread.projectId) ?? null) : null, target, isSiteAdmin).canRead) { derivedCache.unreadByKey.set(key, 0); return 0; }
    let count = 0;
    for (const item of thread.items) if (item.type === 'post' && item.author !== target && item.unreadFor?.includes(target)) count++;
    derivedCache.unreadByKey.set(key, count);
    return count;
  }, [derivedCache, isSiteAdmin, projectsById, viewer]);

  const getUnhandledMentionsForViewer = useCallback((viewerAddr?: string) => {
    const target = viewerAddr ?? viewer;
    const cached = derivedCache.unhandledMentions.get(target);
    if (cached) return cached;
    const results: { thread: Thread; post: ThreadPostItem }[] = [];
    for (const thread of threads) {
      if (!getThreadAccessHelper(thread, thread.projectId ? (projectsById.get(thread.projectId) ?? null) : null, target, isSiteAdmin).canRead) continue;
      for (const item of thread.items) if (item.type === 'post' && item.author !== target && item.unhandledMentionFor?.includes(target)) results.push({ thread, post: item });
    }
    results.sort((a, b) => Number(a.thread.status === 'closed') - Number(b.thread.status === 'closed'));
    derivedCache.unhandledMentions.set(target, results);
    return results;
  }, [derivedCache, isSiteAdmin, projectsById, threads, viewer]);

  const getSubscribedUpdatesForViewer = useCallback((viewerAddr?: string) => {
    const target = viewerAddr ?? viewer;
    const cached = derivedCache.subscribedUpdates.get(target);
    if (cached) return cached;
    const results: { thread: Thread; unreadCount: number }[] = [];
    for (const thread of threads) {
      if (!getThreadAccessHelper(thread, thread.projectId ? (projectsById.get(thread.projectId) ?? null) : null, target, isSiteAdmin).canRead) continue;
      if (!thread.participants.some((p) => p.address === target && p.subscribed)) continue;
      const unreadCount = getUnreadCountForThread(thread, target);
      if (unreadCount > 0) results.push({ thread, unreadCount });
    }
    results.sort((a, b) => Number(a.thread.status === 'closed') - Number(b.thread.status === 'closed'));
    derivedCache.subscribedUpdates.set(target, results);
    return results;
  }, [derivedCache, getUnreadCountForThread, isSiteAdmin, projectsById, threads, viewer]);

  const getDashboardActionableCount = useCallback((viewerAddr?: string) => {
    const target = viewerAddr ?? viewer;
    const cached = derivedCache.actionableCount.get(target);
    if (cached !== undefined) return cached;
    const total = getVisiblePendingMailHolds(target).length + getUnhandledMentionsForViewer(target).length + getSubscribedUpdatesForViewer(target).length;
    derivedCache.actionableCount.set(target, total);
    return total;
  }, [derivedCache, getSubscribedUpdatesForViewer, getUnhandledMentionsForViewer, getVisiblePendingMailHolds, viewer]);

  const computeThreadWakePlan = useCallback(
    (thread: Thread, draftText: string): WakePlan => computeWakePlan(thread, draftText, viewer, identities, skippedWakeByThread[thread.id]),
    [identities, skippedWakeByThread, viewer],
  );
  const getThreadWorkspaceSlug = useCallback((thread: Thread) => getThreadWorkspaceSlugHelper(thread), []);

  // Single live ref updated synchronously during render so stable actions always read fresh state
  const latestState = {
    bootstrapSettled, isSiteAdmin, viewer, identities, workerResources, projects, threads,
    projectsById, threadsById, mailHolds, resourceShares, centerView, activeProjectId, activeThreadId,
    rightPanelOpen, rightPanelMode, openTabsByThread, previewTabByThread, activeFileByThread,
    filesByThread, gitByThread, composerDraftByThread, composerAttachmentsByThread,
    replyTargetByThread, composerQuotesByThread, composerQuoteModeByThread, skippedWakeByThread,
    wikiByProject, activeWikiSlugByProject, userPinnedByViewer, userArchivedByViewer,
    userThreadDraftsByViewer, getProject, getThreadAccess, canPinThread,
  };
  const latestRef = useRef(latestState);
  latestRef.current = latestState;

  const applyBootstrap = useCallback((data: StudioBootstrapResponse) => {
    if (typeof data.peeringEnabled === 'boolean') setPeeringEnabled(data.peeringEnabled);
    const nextAdmin = typeof data.isSiteAdmin === 'boolean' ? data.isSiteAdmin : latestRef.current.isSiteAdmin;
    if (typeof data.isSiteAdmin === 'boolean') {
      latestRef.current.isSiteAdmin = data.isSiteAdmin;
      setIsSiteAdmin(data.isSiteAdmin);
    }
    if (data.viewer) setViewerState(data.viewer);
    if (Array.isArray(data.sites)) setSites(data.sites);
    if (Array.isArray(data.identities)) setIdentities(data.identities);
    if (Array.isArray(data.workerResources)) setWorkerResources(data.workerResources);
    if (Array.isArray(data.workerAccounts)) setWorkerAccounts(data.workerAccounts);
    if (Array.isArray(data.teams)) setTeams(data.teams);
    if (Array.isArray(data.cronjobs)) setCronjobs(data.cronjobs);
    if (Array.isArray(data.secrets)) setSecrets(data.secrets);
    if (Array.isArray(data.projects)) {
      setProjects(data.projects);
      setActiveProjectId((curPid) => {
        if (!curPid || isUncategorizedProjectId(curPid) || data.projects.some((p) => p.id === curPid)) return curPid;
        setCenterView((v) => (v === 'project' || v === 'project-wiki' ? 'project' : v));
        return UNCATEGORIZED_PROJECT_ID;
      });
    }
    if (Array.isArray(data.threads)) {
      const normalized = data.threads.map((t) => ({ ...t, participants: t.participants.map((p) => ({ ...p, triggerPolicy: normalizeTriggerPolicy(p.triggerPolicy) })) }));
      setThreads((prev) => { const prevMap = new Map(prev.map((pt) => [pt.id, pt])); return normalized.map((nt) => mergeThreadPreservingLiveRuns(prevMap.get(nt.id), nt)); });
      const nextProjMap = new Map((Array.isArray(data.projects) ? data.projects : []).map((pr) => [pr.id, pr])), nextViewer = data.viewer || '';
      setActiveThreadId((prevId) => resolveThreadFromRef(normalized, prevId)?.id ?? normalized.find((t) => getThreadAccessHelper(t, t.projectId ? (nextProjMap.get(t.projectId) ?? null) : null, nextViewer, nextAdmin).canRead)?.id ?? normalized[0]?.id ?? '');
    }
    if (data.wikiByProject) setWikiByProject(data.wikiByProject);
    if (data.mailHolds) setMailHolds(data.mailHolds);
    if (data.mailGatePolicy) setMailGatePolicy(data.mailGatePolicy);
    if (data.resourceShares) setResourceShares(data.resourceShares);
    if (Array.isArray(data.approvalHistory)) setApprovalHistory(data.approvalHistory);
    if (data.filesByThread) setFilesByThread((prev) => ({ ...prev, ...data.filesByThread }));
    if (data.foldersByThread) setFoldersByThread((prev) => ({ ...prev, ...data.foldersByThread }));
    if (data.gitByThread) setGitByThread((prev) => ({ ...prev, ...data.gitByThread }));
    if (data.userPinnedByViewer) setUserPinnedByViewer(data.userPinnedByViewer);
    else if (data.userPinnedThreads && data.viewer) setUserPinnedByViewer((prev) => ({ ...prev, [data.viewer]: data.userPinnedThreads! }));
    if (pendingArchiveOpsRef.current === 0) {
      if (data.userArchivedByViewer) setUserArchivedByViewer(data.userArchivedByViewer);
      else if (data.userArchivedThreads && data.viewer) setUserArchivedByViewer((prev) => ({ ...prev, [data.viewer]: data.userArchivedThreads! }));
    }
    if (data.userThreadDraftsByViewer) {
      const clamped: Record<string, NewThreadDraft[]> = {};
      for (const [k, list] of Object.entries(data.userThreadDraftsByViewer)) clamped[k] = list.slice(0, 1);
      setUserThreadDraftsByViewer(clamped);
    } else if (data.userThreadDrafts && data.viewer) {
      setUserThreadDraftsByViewer((prev) => ({ ...prev, [data.viewer]: data.userThreadDrafts!.slice(0, 1) }));
    }
    if (data.preferences?.theme) setThemeState(data.preferences.theme);
    if (data.preferences?.locale === 'zh-CN' || data.preferences?.locale === 'en') {
      i18nRef.current?.syncLocale(data.preferences.locale);
    }
    if (typeof data.preferences?.editorWordWrap === 'boolean') setEditorWordWrapState(data.preferences.editorWordWrap);
    if (typeof data.preferences?.compareSideBySide === 'boolean') setCompareSideBySideState(data.preferences.compareSideBySide);
  }, []);

  useEffect(() => {
    if (!i18n) return undefined;
    return i18n.subscribeUserLocaleChange((nextLocale) => {
      if (backendConnectedRef.current) {
        void api.apiUpdatePreferences({ locale: nextLocale }).catch(() => {});
      }
    });
  }, [i18n]);

  const refreshBootstrapFromBackend = useCallback(async () => {
    try { applyBootstrap(await api.fetchStudioBootstrap()); } catch { /* transient */ }
  }, [applyBootstrap]);

  const loadThreadWorkspace = useCallback(async (threadId: string, force = false) => {
    if (!backendConnectedRef.current || !threadId) return;
    if (!force && loadedWorkspacesRef.current.has(threadId)) return;
    loadedWorkspacesRef.current.add(threadId);
    const [filesRes, gitRes] = await Promise.allSettled([api.apiListWorkspaceFiles(threadId), api.apiGetWorkspaceGitStatus(threadId)]);
    if (filesRes.status === 'fulfilled' && filesRes.value) {
      const serverFiles = filesRes.value.files ?? [];
      setFilesByThread((prev) => {
        const dirtyMap = new Map((prev[threadId] ?? []).filter((f) => f.content !== f.savedContent).map((f) => [f.path, f]));
        return { ...prev, [threadId]: serverFiles.map((sf) => { const d = dirtyMap.get(sf.path); return d ? { ...sf, content: d.content } : sf; }) };
      });
      if (filesRes.value.folders) setFoldersByThread((prev) => ({ ...prev, [threadId]: filesRes.value.folders! }));
    }
    if (gitRes.status === 'fulfilled' && gitRes.value) setGitByThread((prev) => ({ ...prev, [threadId]: gitRes.value }));
  }, []);

  // Bootstrap + SSE stream + recovery
  useEffect(() => {
    let cancelled = false;
    let closeSse: (() => void) | null = null;
    const recovery = createStreamRecovery({
      onRestoring: setStreamReconnecting,
      refreshAll: async () => { const data = await api.fetchStudioBootstrap(); if (!cancelled) applyBootstrap(data); },
      refreshThread: async (threadId) => {
        const next = await api.apiGetThread(threadId);
        if (!cancelled) setThreads((prev) => prev.map((t) => (t.id === threadId ? mergeThreadPreservingLiveRuns(t, next) : t)));
      },
    });

    const resync = () => {
      const targets = new Set<string>();
      if (latestRef.current.activeThreadId) targets.add(latestRef.current.activeThreadId);
      for (const t of latestRef.current.threads) {
        if (t.items.some((item) => item.type === 'run' && item.status === 'running')) targets.add(t.id);
      }
      recovery.resync([...targets]);
    };

    const reconcileInitialRoute = (authThreads: readonly Thread[], authProjects: readonly Project[], authViewer: string, authAdmin = false) => {
      if (userNavigatedRef.current) { setBootstrapSettled(true); return; }
      const init = initialRouteRef.current;
      if (init.centerView === 'thread') {
        const matched = resolveThreadFromRef(authThreads, init.threadRef);
        const proj = matched?.projectId ? (authProjects.find((pr) => pr.id === matched.projectId) ?? null) : null;
        if (matched && getThreadAccessHelper(matched, proj, authViewer, authAdmin).canRead) {
          setActiveThreadId(matched.id);
          if (init.editorFile) {
            const tf = init.editorFile;
            setOpenTabsByThread((p) => ((p[matched.id] ?? []).includes(tf) ? p : { ...p, [matched.id]: [...(p[matched.id] ?? []), tf] }));
            setActiveFileByThread((p) => ({ ...p, [matched.id]: p[matched.id] ?? tf }));
          }
          if (backendConnectedRef.current && init.rightPanelMode === 'editor' && (init.rightPanelOpen ?? true)) void loadThreadWorkspace(matched.id);
        } else setCenterView('dashboard');
      } else if (init.centerView === 'project' || init.centerView === 'project-wiki') {
        if (isUncategorizedProjectId(init.projectId)) { setActiveProjectId(UNCATEGORIZED_PROJECT_ID); setCenterView('project'); }
        else {
          const proj = init.projectId ? authProjects.find((p) => p.id === init.projectId) : undefined;
          if (!proj || !canViewProjectHelper(proj, authViewer, authAdmin)) { setCenterView('dashboard'); setActiveProjectId(null); }
        }
      }
      setBootstrapSettled(true);
    };

    void (async () => {
      try {
        const bootstrap = await api.fetchStudioBootstrap();
        if (cancelled) return;
        applyBootstrap(bootstrap);
        reconnectAttemptRef.current = 0;
        if (reconnectRetryRef.current) { clearTimeout(reconnectRetryRef.current); reconnectRetryRef.current = null; }
        backendConnectedRef.current = true;
        setBackendConnected(true);
        setStreamReconnecting(false);
        reconcileInitialRoute(bootstrap.threads ?? [], bootstrap.projects ?? [], bootstrap.viewer || '', Boolean(bootstrap.isSiteAdmin));

        let cursor = { bootId: bootstrap.bootId, currentSeq: bootstrap.currentSeq };
        closeSse = api.openStudioEventStream((evt) => {
          if (cancelled) return;
          if (evt.type === 'hello' && evt.payload && typeof evt.payload === 'object') {
            const hello = evt.payload as StudioHello;
            recovery.connected();
            if (needsSnapshot(hello, cursor)) resync();
            cursor = { bootId: hello.bootId, currentSeq: hello.replayFromSeq ?? hello.currentSeq };
            return;
          }
          if (evt.type === 'resync_required') { resync(); return; }
          if (evt.type === 'bootstrap' && evt.payload && typeof evt.payload === 'object' && 'threads' in evt.payload) {
            applyBootstrap(evt.payload as StudioBootstrapResponse);
            return;
          }

          let innerPayload: unknown = evt.payload;
          let eventThreadId: string | null = null;
          let eventEmittedAt: string | undefined;
          if (evt.payload && typeof evt.payload === 'object') {
            const env = evt.payload as { seq?: number; threadId?: string | null; emittedAt?: string; payload?: unknown };
            if (typeof env.seq === 'number') cursor.currentSeq = Math.max(cursor.currentSeq ?? 0, env.seq);
            if (typeof env.threadId === 'string') eventThreadId = env.threadId;
            if (typeof env.emittedAt === 'string') eventEmittedAt = env.emittedAt;
            if ('payload' in env && env.payload !== undefined) innerPayload = env.payload;
          }

          if (evt.type === 'run_frames' && innerPayload && typeof innerPayload === 'object') {
            const rf = innerPayload as { runId?: string; turnId?: string; attemptId?: string; firstFrameSeq?: number; lastFrameSeq?: number; rawFrames?: string[] };
            if (rf.runId && Array.isArray(rf.rawFrames) && rf.rawFrames.length > 0) {
              const baseSeq = typeof rf.firstFrameSeq === 'number' ? rf.firstFrameSeq : 1;
              const incoming: ThreadRunFrame[] = rf.rawFrames.map((rawJson, idx) => ({
                frameSeq: baseSeq + idx, rawJson, ...(eventEmittedAt ? { createdAt: eventEmittedAt } : {}),
              }));
              setThreads((prev) => prev.map((t) => {
                if (eventThreadId && t.id !== eventThreadId) return t;
                let touched = false;
                const nextItems = t.items.map((item) => {
                  if (item.type !== 'run' || item.runId !== rf.runId) return item;
                  touched = true;
                  return mergeRunFrames(item, { turnId: rf.turnId, attemptId: rf.attemptId, lastFrameSeq: rf.lastFrameSeq, frames: incoming });
                });
                return touched ? { ...t, items: nextItems } : t;
              }));
            }
            return;
          }

          if (evt.type === 'run_updated' && innerPayload && typeof innerPayload === 'object') {
            const ru = innerPayload as Partial<ThreadRunItem> & { threadId?: string; streamPreview?: string | null; hopBudgetPaused?: boolean };
            const targetThreadId = ru.threadId ?? eventThreadId;
            const matchedRun = latestRef.current.threads.some(
              (th) => (!targetThreadId || th.id === targetThreadId) && th.items.some((item) => item.type === 'run' && item.runId === ru.runId),
            );
            if (ru.runId) {
              setThreads((prev) => prev.map((t) => {
                if (targetThreadId && t.id !== targetThreadId) return t;
                let touched = false;
                const nextItems = t.items.map((item) => {
                  if (item.type !== 'run' || item.runId !== ru.runId || isStaleRunUpdate(item, ru)) return item;
                  touched = true;
                  const resetFrames = Boolean(ru.attemptId && item.attemptId && ru.attemptId !== item.attemptId);
                  return {
                    ...item, turnId: ru.turnId ?? item.turnId, attemptId: ru.attemptId ?? item.attemptId, status: ru.status ?? item.status,
                    deliveryStage: ru.status && ru.status !== 'running' ? undefined : ru.deliveryStage !== undefined ? ru.deliveryStage : item.deliveryStage,
                    turnStatus: ru.turnStatus ?? item.turnStatus, attemptStatus: ru.attemptStatus ?? item.attemptStatus,
                    workerId: ru.workerId ?? item.workerId, harness: ru.harness ?? item.harness, sessionId: ru.sessionId ?? item.sessionId,
                    lastCheckpointSeq: ru.lastCheckpointSeq ?? item.lastCheckpointSeq, claimedAt: ru.claimedAt ?? item.claimedAt,
                    finishedAt: ru.finishedAt ?? item.finishedAt, leaseExpiresAt: ru.leaseExpiresAt ?? item.leaseExpiresAt,
                    cancelRequestedAt: ru.cancelRequestedAt ?? item.cancelRequestedAt, summary: ru.summary !== undefined ? ru.summary : item.summary,
                    streamPreview: ru.streamPreview === null || (ru.status && ru.status !== 'running' && ru.streamPreview === undefined) ? undefined : ru.streamPreview !== undefined ? ru.streamPreview : item.streamPreview,
                    events: Array.isArray(ru.events) ? ru.events : item.events, producedPostSeq: ru.producedPostSeq ?? item.producedPostSeq,
                    rawFrames: resetFrames ? [] : item.rawFrames,
                    lastFrameSeq: resetFrames ? ru.lastFrameSeq ?? 0 : Math.max(item.lastFrameSeq ?? 0, ru.lastFrameSeq ?? 0) || item.lastFrameSeq,
                    usage: ru.usage ?? item.usage,
                  };
                });
                return touched ? { ...t, items: nextItems } : t;
              }));
            }
            if (!matchedRun || (ru.status !== undefined && ru.status !== 'running') || ru.hopBudgetPaused) {
              const knownThread = targetThreadId ? latestRef.current.threadsById.has(targetThreadId) : false;
              recovery.refresh(knownThread ? targetThreadId! : undefined);
            }
            return;
          }

          if (evt.type === 'worker_login_updated' && innerPayload && typeof innerPayload === 'object') {
            const ls = innerPayload as WorkerLoginSession;
            if (ls.id) {
              for (const l of loginUpdateListenersRef.current) { try { l(ls); } catch { /* ignore */ } }
              if (ls.status === 'completed' && ls.committedSlot) setWorkerAccounts((p) => upsertById(p, ls.committedSlot!, true));
            }
            return;
          }
          if (evt.type === 'worker_accounts_updated') {
            const p = innerPayload && typeof innerPayload === 'object' ? (innerPayload as { accounts?: WorkerAccountSlot[]; workerAccounts?: WorkerAccountSlot[]; identities?: Identity[] }) : null;
            const list = Array.isArray(p?.accounts) ? p.accounts : Array.isArray(p?.workerAccounts) ? p.workerAccounts : null;
            if (list) setWorkerAccounts(list); else void api.fetchWorkerAccounts().then((a) => { if (!cancelled && Array.isArray(a)) setWorkerAccounts(a); }).catch(() => {});
            if (Array.isArray(p?.identities)) setIdentities(p.identities);
            return;
          }
          if (evt.type === 'presence_updated' && innerPayload && typeof innerPayload === 'object') {
            const p = innerPayload as { address?: string; status?: Identity['status'] };
            if (p.address && p.status) {
              setIdentities((prev) => prev.map((id) => (sameIdentity(id.address, p.address) && id.status !== 'archived' ? { ...id, status: p.status! } : id)));
            }
            return;
          }
          if (evt.type === 'gate_policy_updated' && innerPayload && typeof innerPayload === 'object') {
            setMailGatePolicy(innerPayload as MailGatePolicy);
            return;
          }
          if (evt.type === 'teams_updated') {
            const p = innerPayload && typeof innerPayload === 'object' ? (innerPayload as { teams?: StudioTeam[] }) : null;
            if (Array.isArray(p?.teams)) setTeams(p.teams); else void api.fetchStudioTeams().then((t) => { if (!cancelled && Array.isArray(t)) setTeams(t); }).catch(() => {});
            return;
          }
          if (evt.type === 'cronjob_updated' && innerPayload && typeof innerPayload === 'object' && 'id' in innerPayload) { setCronjobs((p) => upsertById(p, innerPayload as Cronjob, true)); return; }
          if (evt.type === 'cronjob_deleted') { const id = innerPayload && typeof innerPayload === 'object' ? (innerPayload as { id?: string }).id : undefined; if (id) setCronjobs((p) => p.filter((j) => j.id !== id)); return; }
          if (evt.type === 'secret_updated' && innerPayload && typeof innerPayload === 'object' && 'id' in innerPayload) { setSecrets((p) => upsertById(p, innerPayload as UserSecret).sort((a, b) => a.name.localeCompare(b.name))); return; }
          if (evt.type === 'secret_deleted') { const id = innerPayload && typeof innerPayload === 'object' ? (innerPayload as { id?: string }).id : undefined; if (id) setSecrets((p) => p.filter((s) => s.id !== id)); return; }

          if (innerPayload && typeof innerPayload === 'object') {
            const p = innerPayload as {
              thread?: Thread; hold?: MailGateHold; resourceShare?: ResourceShare; agent?: Identity;
              workerResources?: WorkerResource[]; workerAccounts?: WorkerAccountSlot[];
              identities?: Identity[];
              teams?: StudioTeam[]; approvalRecord?: ApprovalHistoryItem;
            };
            if (Array.isArray(p.identities)) setIdentities(p.identities);
            if (p.agent?.address) {
              const a = p.agent;
              setIdentities((prev) => prev.some((id) => sameIdentity(id.address, a.address))
                ? prev.map((id) => (sameIdentity(id.address, a.address) ? a : id)) : [...prev, a]);
            }
            if (Array.isArray(p.workerResources)) setWorkerResources(p.workerResources);
            if (Array.isArray(p.workerAccounts)) setWorkerAccounts(p.workerAccounts);
            if (Array.isArray(p.teams)) setTeams(p.teams);
            if (p.approvalRecord?.id) setApprovalHistory((prev) => upsertById(prev, p.approvalRecord!, true));
            if (p.thread?.id) {
              const u = p.thread;
              setThreads((prev) => prev.some((t) => t.id === u.id)
                ? prev.map((t) => (t.id === u.id ? mergeThreadPreservingLiveRuns(t, u) : t)) : [u, ...prev]);
            }
            if (p.hold?.id) setMailHolds((prev) => upsertById(prev, p.hold!));
            if (p.resourceShare?.id) setResourceShares((prev) => upsertById(prev, p.resourceShare!));
          }
          const knownPost = evt.type === 'post_created' && Boolean(eventThreadId && latestRef.current.threadsById.has(eventThreadId));
          recovery.refresh(knownPost ? eventThreadId! : undefined);
        }, recovery.disconnected, bootstrap);
      } catch (err) {
        backendConnectedRef.current = false;
        setBackendConnected(false);
        if (cancelled) return;
        if (err instanceof api.ApiError && err.status === 401) {
          const d = err.details && typeof err.details === 'object' ? (err.details as { code?: string; issuer?: string; subject?: string }) : undefined;
          setAuthState(d?.code === 'unmapped_user' ? { kind: 'unmapped', issuer: d.issuer, subject: d.subject } : { kind: 'unauthorized', message: err.message });
          setBootstrapSettled(true);
        } else if (usingInitialBootstrapRef.current) {
          setBootstrapSettled(true);
        } else {
          setStreamReconnecting(true);
          setBootstrapSettled(true);
          const delay = Math.min(10_000, 2_000 * Math.pow(2, reconnectAttemptRef.current));
          reconnectAttemptRef.current += 1;
          reconnectRetryRef.current = setTimeout(() => {
            reconnectRetryRef.current = null;
            if (!cancelled) setSessionEpoch((n) => n + 1);
          }, delay);
        }
      }
    })();

    return () => {
      cancelled = true;
      if (reconnectRetryRef.current) { clearTimeout(reconnectRetryRef.current); reconnectRetryRef.current = null; }
      recovery.close();
      closeSse?.();
    };
  }, [applyBootstrap, loadThreadWorkspace, sessionEpoch]);

  // Browser Back/Forward sync
  useEffect(() => {
    if (typeof window === 'undefined') return undefined;
    const handlePopState = () => {
      const route = parseStudioLocation(window.location);
      const cur = latestRef.current;
      userNavigatedRef.current = true;
      initialRouteRef.current = route;
      skipNextHistoryWriteRef.current = true;
      lastWrittenPathRef.current = window.location.pathname;
      const nextFocus = route.centerView === 'thread' ? (route.focusSeq ?? null) : null;
      lastWrittenFocusRef.current = nextFocus;
      replaceNextFocusRef.current = false;

      if (route.centerView === 'thread') {
        const matched = resolveThreadFromRef(cur.threads, route.threadRef);
        const proj = matched?.projectId ? (cur.projectsById.get(matched.projectId) ?? null) : null;
        const canOpen = (!cur.bootstrapSettled && Boolean(route.threadRef)) || Boolean(matched && getThreadAccessHelper(matched, proj, cur.viewer, cur.isSiteAdmin).canRead);
        if (!canOpen) { setCenterView('dashboard'); setActiveProjectId(null); setThreadFocusSeqState(null); return; }
        const tid = matched?.id ?? route.threadRef!;
        setActiveThreadId(tid); setActiveProjectId(null); setCenterView('thread'); setThreadFocusSeqState(nextFocus);
        setRightPanelOpen(route.rightPanelOpen ?? defaultRightPanelOpen());
        setRightPanelMode(route.rightPanelMode ?? 'info');
        setFileBrowserOpenState(route.fileBrowserOpen ?? false);
        if (cur.bootstrapSettled && matched) {
          if (route.editorFile) {
            const tf = route.editorFile;
            setOpenTabsByThread((p) => ((p[matched.id] ?? []).includes(tf) ? p : { ...p, [matched.id]: [...(p[matched.id] ?? []), tf] }));
            setActiveFileByThread((p) => ({ ...p, [matched.id]: tf }));
          }
          if (route.postSeq !== undefined) setScrollTargetSeq({ seq: route.postSeq, nonce: ++scrollNonceRef.current });
          else setScrollTargetSeq(null);
          if (backendConnectedRef.current && route.rightPanelMode === 'editor' && (route.rightPanelOpen ?? true)) void loadThreadWorkspace(matched.id);
        }
        return;
      }

      setThreadFocusSeqState(null);
      if (route.centerView === 'project' || route.centerView === 'project-wiki') {
        if (isUncategorizedProjectId(route.projectId)) { setActiveProjectId(UNCATEGORIZED_PROJECT_ID); setWikiDraftMode('view'); setCenterView('project'); return; }
        const proj = route.projectId ? cur.projectsById.get(route.projectId) : undefined;
        const resolvedId = !cur.bootstrapSettled && route.projectId ? route.projectId : proj && canViewProjectHelper(proj, cur.viewer, cur.isSiteAdmin) ? proj.id : null;
        if (resolvedId) {
          setActiveProjectId(resolvedId);
          if (route.wikiSlug) setActiveWikiSlugByProject((p) => ({ ...p, [resolvedId]: route.wikiSlug! }));
          setWikiDraftMode('view'); setCenterView(route.centerView);
        } else { setCenterView('dashboard'); setActiveProjectId(null); }
        return;
      }

      setCenterView(route.centerView);
      setSettingsSection(route.settingsSection ?? 'general');
      setActiveProjectId(null);
      setWikiDraftMode('view');
    };
    window.addEventListener('popstate', handlePopState);
    return () => window.removeEventListener('popstate', handlePopState);
  }, [loadThreadWorkspace]);

  // History push/replace sync
  useEffect(() => {
    if (!bootstrapSettled || typeof window === 'undefined') return;
    const projectWikiSlug = activeProjectId ? (activeWikiSlugByProject[activeProjectId] ?? wikiByProject[activeProjectId]?.[0]?.slug ?? null) : null;
    let nextUrl = buildStudioUrl({
      centerView, settingsSection, threadId: activeThreadId, projectId: activeProjectId,
      wikiSlug: projectWikiSlug, rightPanelOpen, rightPanelMode, fileBrowserOpen,
      activeEditorFile: activeThreadId ? (activeFileByThread[activeThreadId] ?? null) : null,
      scrollPostSeq: centerView === 'thread' ? scrollTargetSeq?.seq : undefined,
      focusPostSeq: centerView === 'thread' && threadFocusSeq !== null ? threadFocusSeq : undefined,
    });
    const nextPathname = nextUrl.split(/[?#]/)[0] || '/';
    const nextFocus = centerView === 'thread' ? threadFocusSeq : null;
    const focusChanged = nextFocus !== lastWrittenFocusRef.current;
    if (centerView === 'project-wiki' && window.location.pathname === nextPathname && window.location.hash && !window.location.hash.startsWith('#post-')) {
      nextUrl = `${nextUrl}${window.location.hash}`;
    }

    const currentUrl = `${window.location.pathname}${window.location.search}${window.location.hash}`;
    const finishSync = () => {
      hasSyncedInitialUrlRef.current = true; skipNextHistoryWriteRef.current = false;
      optimisticSwapRef.current = false; replaceNextFocusRef.current = false;
      lastWrittenPathRef.current = nextPathname; lastWrittenFocusRef.current = nextFocus;
    };
    if (nextUrl === currentUrl || skipNextHistoryWriteRef.current) { finishSync(); return; }
    const shouldReplace = (!hasSyncedInitialUrlRef.current && !userNavigatedRef.current) || optimisticSwapRef.current || (nextPathname === lastWrittenPathRef.current && (!focusChanged || replaceNextFocusRef.current));
    try { window.history[shouldReplace ? 'replaceState' : 'pushState'](null, '', nextUrl); } catch { /* iframe */ }
    finishSync();
  }, [
    bootstrapSettled, centerView, settingsSection, activeThreadId, activeProjectId,
    activeWikiSlugByProject, wikiByProject, rightPanelOpen, rightPanelMode,
    fileBrowserOpen, activeFileByThread, scrollTargetSeq, threadFocusSeq,
  ]);

  useEffect(() => {
    if (typeof document !== 'undefined') document.documentElement.dataset.theme = theme;
  }, [theme]);

  // Permanently-stable action object (created ONCE — reads fresh state via latestRef!)
  const actions = useMemo<StudioApi>(() => {
    const syncThread = (threadId: string, srv: Thread | undefined) => {
      if (srv?.id) setThreads((prev) => prev.map((t) => (t.id === threadId ? srv : t)));
    };
    const syncProject = (projectId: string, srv: Project | undefined) => {
      if (srv?.id) setProjects((prev) => prev.map((p) => (p.id === projectId ? srv : p)));
    };
    const mapThread = (threadId: string, fn: (t: Thread) => Thread) =>
      setThreads((prev) => prev.map((t) => (t.id === threadId ? fn(t) : t)));
    const mapProject = (projectId: string, fn: (p: Project) => Project) =>
      setProjects((prev) => prev.map((p) => (p.id === projectId ? fn(p) : p)));
    const appendProjectEvent = (projectId: string, actor: string, action: string) =>
      setThreads((prev) => prev.map((t) => (t.projectId === projectId ? { ...t, items: [...t.items, makeEventItem(actor, action)] } : t)));
    const withCanTalk = (threadId: string) => {
      const cur = latestRef.current;
      const t = cur.threadsById.get(threadId);
      return t && cur.getThreadAccess(t).canTalk ? t : null;
    };
    const withCanManageProject = (projectId: string) => {
      const cur = latestRef.current;
      const p = cur.projectsById.get(projectId);
      return p && canManageProjectHelper(p, cur.viewer, cur.isSiteAdmin) ? p : null;
    };
    const runCatch = async <T,>(fn: () => Promise<T>, fallback?: string): Promise<T | { error: string }> => {
      try { return await fn(); } catch (err) { return { error: errMessage(err, fallback) }; }
    };
    const stripSlashes = (p: string) => p.trim().replace(/^\/+|\/+$/g, '');
    const commitLoginSlot = (session: WorkerLoginSession) => {
      if (session.status === 'completed' && session.committedSlot) {
        setWorkerAccounts((prev) => upsertById(prev, session.committedSlot!, true));
      }
    };
    const refreshSecretsBg = () => {
      void api.fetchUserSecrets().then((l) => { if (Array.isArray(l)) setSecrets(l); }).catch(() => {});
    };

    const apiObj: StudioApi = {
      setTheme(nextTheme) {
        setThemeState(nextTheme);
        if (backendConnectedRef.current) void api.apiUpdatePreferences({ theme: nextTheme }).catch(() => {});
      },
      openDashboard() { userNavigatedRef.current = true; setCenterView('dashboard'); setActiveProjectId(null); },
      openGlobalWiki() { userNavigatedRef.current = true; setCenterView('wiki'); setActiveProjectId(null); setWikiDraftMode('view'); },
      openCronjobsPage() { userNavigatedRef.current = true; setCenterView('cronjobs'); setActiveProjectId(null); },
      openCronjobModal(options) {
        setCronjobModalState({ open: true, editJob: options?.editJob ?? null, defaultKind: options?.defaultKind ?? 'cron', defaultThreadId: options?.defaultThreadId ?? null });
      },
      closeCronjobModal() { setCronjobModalState({ open: false }); },

      createCronjob: (input) => runCatch(async () => { const job = await api.apiCreateCronjob(input); setCronjobs((p) => upsertById(p, job, true)); return { job }; }),
      updateCronjob: (jobId, patch) => runCatch(async () => { const job = await api.apiUpdateCronjob(jobId, patch); setCronjobs((p) => p.map((j) => (j.id === job.id ? job : j))); return { job }; }),
      deleteCronjob: (jobId) => runCatch(async () => { await api.apiDeleteCronjob(jobId); setCronjobs((p) => p.filter((j) => j.id !== jobId)); return { deleted: true }; }),
      runCronjobNow: (jobId, forcePrompt = false) => runCatch(async () => {
        const res = await api.apiRunCronjobNow(jobId, forcePrompt);
        setCronjobs((p) => p.map((j) => (j.id === res.job.id ? res.job : j)));
        return { job: res.job, run: res.run };
      }),
      fetchCronjobRuns: (jobId) => runCatch(async () => {
        const detail = await api.fetchCronjobDetail(jobId);
        setCronjobs((p) => p.map((j) => (j.id === detail.job.id ? detail.job : j)));
        return { runs: detail.runs };
      }),

      createUserSecret: (input) => runCatch(async () => {
        const secret = await api.apiCreateUserSecret(input);
        setSecrets((p) => upsertById(p, secret).sort((a, b) => a.name.localeCompare(b.name)));
        return { secret };
      }),
      updateUserSecret: (secretId, patch) => runCatch(async () => {
        const secret = await api.apiUpdateUserSecret(secretId, patch);
        setSecrets((p) => p.map((s) => (s.id === secret.id ? secret : s)).sort((a, b) => a.name.localeCompare(b.name)));
        return { secret };
      }),
      deleteUserSecret: (secretId) => runCatch(async () => { await api.apiDeleteUserSecret(secretId); setSecrets((p) => p.filter((s) => s.id !== secretId)); return { deleted: true }; }),
      fetchUserSecretAccesses: (secretId) => runCatch(async () => ({ detail: await api.fetchUserSecretAccesses(secretId) })),
      mintSecretLeases: (input) => runCatch(async () => { const leases = await api.apiMintSecretLeases(input); recordMintedSecretLeases(leases); refreshSecretsBg(); return { leases }; }),
      revokeSecretLease: (leaseId) => runCatch(async () => { const lease = await api.apiRevokeSecretLease(leaseId); refreshSecretsBg(); return { lease }; }),

      openUserSettings(section = 'general') { userNavigatedRef.current = true; setSettingsSection(section); setCenterView('settings'); setActiveProjectId(null); },
      closeSpawnAgentModal() { setSpawnAgentModalOpen(false); setSpawnAgentOriginThreadId(null); },
      async spawnAgent(input) {
        const cur = latestRef.current;
        const worker = cur.workerResources.find((w) => w.address === input.workerAddress);
        if (!worker) return { error: '请选择一个可用的 Worker 资源' };
        const nameErr = validateAgentName(input.name?.trim() ?? '', worker.site, cur.identities);
        if (nameErr) return { error: nameErr };
        return runCatch(async () => {
          const created = await api.apiSpawnStudioAgent(input);
          setIdentities((p) => (p.some((i) => i.address === created.address) ? p.map((i) => (i.address === created.address ? created : i)) : [...p, created]));
          void refreshBootstrapFromBackend();
          return { identity: created };
        }, '创建智能体失败');
      },
      async spawnAndOpenAgentProfile(anchorEl, options) {
        const r = anchorEl?.getBoundingClientRect();
        const vw = typeof window !== 'undefined' ? window.innerWidth : 1280, vh = typeof window !== 'undefined' ? window.innerHeight : 800;
        const anchorRect = r && (r.width > 0 || r.height > 0)
          ? { left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height }
          : { left: Math.round(vw / 2 - 120), right: Math.round(vw / 2 + 120), top: Math.round(vh / 2 - 160), bottom: Math.round(vh / 2 - 120), width: 240, height: 40 };
        const firstWorker = latestRef.current.workerResources[0];
        if (!firstWorker) return { error: '请选择一个可用的 Worker 资源' };
        const res = await apiObj.spawnAgent({ workerAddress: firstWorker.address, originThreadId: options?.originThreadId ?? undefined });
        if (res.identity) { options?.onSpawned?.(res.identity); setIdentityPopoverState({ address: res.identity.address, anchorRect }); }
        return res;
      },
      openSpawnAgentModal(originThreadId) {
        setSpawnAgentOriginThreadId(originThreadId ?? null);
        setSpawnAgentModalOpen(true);
      },
      async updateAgent(address, input) {
        const cur = latestRef.current, target = cur.identities.find((id) => id.address === address);
        if (!target) return { error: `未找到智能体 ${address}` };
        const nameErr = validateAgentName(input.name?.trim() ?? '', target.site, cur.identities, target.address);
        if (nameErr) return { error: nameErr };
        const { workerAddress: _w, ...safeInput } = input as UpdateAgentInput & { workerAddress?: string };
        return runCatch(async () => {
          const u = await api.apiUpdateStudioAgent(address, safeInput);
          setIdentities((p) => p.map((id) => (id.address === address || id.address === u.address ? u : id)));
          if (u.address !== address) {
            setThreads((p) => p.map((t) => ({
              ...t, summaryAgent: t.summaryAgent === address ? u.address : t.summaryAgent,
              participants: t.participants.map((pt) => (pt.address === address ? { ...pt, address: u.address } : pt)),
              items: t.items.map((it) => (it.type === 'run' && it.agent === address ? { ...it, agent: u.address } : it.type === 'post' && it.author === address ? { ...it, author: u.address } : it)),
            })));
            setComposerDraftByThread((p) => Object.fromEntries(Object.entries(p).map(([tid, txt]) => [tid, replaceAgentMentionHandles(txt, address, u.address)])));
            setIdentityPopoverState((p) => (p?.address === address ? { ...p, address: u.address } : p));
            setLastAgentRename((p) => ({ fromAddress: address, toAddress: u.address, seq: (p?.seq ?? 0) + 1 }));
          }
          void refreshBootstrapFromBackend();
          return { identity: u };
        }, '更新智能体失败');
      },
      archiveAgent(address) {
        const archivedAt = nowTime();
        setIdentities((prev) => prev.map((id) => (id.address === address ? { ...id, status: 'archived', archived: true, archivedAt } : id)));
        if (backendConnectedRef.current) {
          void api.apiArchiveStudioAgent(address)
            .then((u) => { if (u?.address) setIdentities((prev) => prev.map((id) => (id.address === u.address ? u : id))); })
            .catch(() => {});
        }
      },

      openProjectDashboard(projectId) {
        const cur = latestRef.current;
        if (isUncategorizedProjectId(projectId)) { userNavigatedRef.current = true; setActiveProjectId(UNCATEGORIZED_PROJECT_ID); setWikiDraftMode('view'); setCenterView('project'); return; }
        const proj = cur.projectsById.get(projectId);
        if (!proj || !canViewProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return;
        userNavigatedRef.current = true; setActiveProjectId(projectId); setWikiDraftMode('view'); setCenterView('project');
      },
      openProjectWiki(projectId, slug) {
        const cur = latestRef.current;
        const proj = cur.projectsById.get(projectId);
        if (!proj || !canViewProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return;
        userNavigatedRef.current = true; setActiveProjectId(projectId);
        if (slug) setActiveWikiSlugByProject((p) => ({ ...p, [projectId]: slug }));
        setWikiDraftMode('view'); setCenterView('project-wiki');
      },
      openThread(threadId, scrollToSeq) {
        const cur = latestRef.current;
        const target = cur.threadsById.get(threadId);
        if (!target || !cur.getThreadAccess(target).canRead) return;
        userNavigatedRef.current = true; setActiveThreadId(threadId); setCenterView('thread'); setActiveProjectId(null);
        if (threadId !== cur.activeThreadId || scrollToSeq === undefined) setThreadFocusSeqState(null);
        setScrollTargetSeq(scrollToSeq !== undefined ? { seq: scrollToSeq, nonce: ++scrollNonceRef.current } : null);
        mapThread(threadId, (t) => ({ ...t, items: markPostsReadForViewer(t.items, cur.viewer) }));
        if (backendConnectedRef.current) {
          void api.apiMarkThreadRead(threadId, getMaxSeq(target.items)).catch(() => {});
          if (cur.rightPanelOpen && cur.rightPanelMode === 'editor') void loadThreadWorkspace(threadId);
        }
      },
      setThreadFocusSeq(seq, options) { userNavigatedRef.current = true; replaceNextFocusRef.current = Boolean(options?.replace); setThreadFocusSeqState(seq); },
      setSidebarSearch: setSidebarSearchState,
      setTimelineFilter: setTimelineFilterState,
      setIdentityPopover: setIdentityPopoverState,
      setDirectoryOpen: setDirectoryOpenState,
      openNewThreadModal(defaultProjectId) { setNewThreadDefaultProjectId(defaultProjectId ?? null); setNewThreadModalOpen(true); },
      closeNewThreadModal() { setNewThreadModalOpen(false); },
      saveThreadDraft(input) {
        const cur = latestRef.current, existingId = input.id || cur.userThreadDraftsByViewer[cur.viewer]?.[0]?.id || null, id = existingId || `draft-${shortHex(6)}`;
        const draft: NewThreadDraft = { id, title: input.title, prompt: input.prompt, projectId: input.projectId, summaryAgent: input.summaryAgent, updatedAt: nowTime() };
        setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: upsertThreadDraftHelper(p[cur.viewer] ?? [], draft) }));
        if (backendConnectedRef.current) {
          const payload = { title: input.title, prompt: input.prompt, projectId: input.projectId, summaryAgent: input.summaryAgent };
          void (existingId ? api.apiUpdateThreadDraft(existingId, payload) : api.apiCreateThreadDraft(payload)).then((srv) => { if (srv?.id) setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: upsertThreadDraftHelper(p[cur.viewer] ?? [], srv) })); }).catch(() => {});
        }
        return id;
      },
      deleteThreadDraft(draftId) {
        const cur = latestRef.current, existingIds = (cur.userThreadDraftsByViewer[cur.viewer] ?? []).map((d) => d.id);
        const targets = draftId ? Array.from(new Set([draftId, ...existingIds])) : existingIds;
        setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: deleteThreadDraftHelper(p[cur.viewer] ?? [], draftId) }));
        if (backendConnectedRef.current) for (const tid of targets) void api.apiDeleteThreadDraft(tid).catch(() => {});
      },
      setNewProjectModalOpen: setNewProjectModalOpenState,
      selectThreadRun(threadId, runId) { setSelectedRunIdByThread((p) => ({ ...p, [threadId]: runId })); },
      openRunInspector(runId, threadId) {
        const cur = latestRef.current;
        const tid = threadId ?? cur.threads.find((t) => t.items.some((item) => item.type === 'run' && (item.runId === runId || item.id === runId)))?.id ?? cur.activeThreadId;
        if (tid) setSelectedRunIdByThread((p) => ({ ...p, [tid]: runId }));
        setRightPanelOpen(true); setRightPanelMode('runs');
      },

      markMentionHandled(threadId, postSeq) {
        const v = latestRef.current.viewer;
        mapThread(threadId, (t) => ({
          ...t,
          items: t.items.map((item) =>
            item.type === 'post' && item.seq === postSeq && item.unhandledMentionFor
              ? { ...item, unhandledMentionFor: item.unhandledMentionFor.filter((a) => a !== v) } : item,
          ),
        }));
        if (backendConnectedRef.current) void api.apiMarkMentionHandled(threadId, postSeq).catch(() => {});
      },
      markAllMentionsHandled() {
        const cur = latestRef.current;
        const wm = Object.fromEntries(cur.threads.filter((t) => cur.getThreadAccess(t).canRead).map((t) => [t.id, getMaxSeq(t.items)]));
        setThreads((prev) => prev.map((t) => (!cur.getThreadAccess(t).canRead ? t : {
          ...t, items: t.items.map((item) => (item.type === 'post' && item.unhandledMentionFor?.includes(cur.viewer) ? { ...item, unhandledMentionFor: item.unhandledMentionFor.filter((a) => a !== cur.viewer) } : item)),
        })));
        if (backendConnectedRef.current) void api.apiHandleAllMentions(wm).catch(() => {});
      },
      markThreadRead(threadId) {
        const cur = latestRef.current;
        const target = cur.threadsById.get(threadId);
        mapThread(threadId, (t) => ({ ...t, items: markPostsReadForViewer(t.items, cur.viewer) }));
        if (backendConnectedRef.current) void api.apiMarkThreadRead(threadId, target ? getMaxSeq(target.items) : undefined).catch(() => {});
      },
      markAllThreadsRead() {
        const cur = latestRef.current;
        const wm = Object.fromEntries(cur.threads.filter((t) => cur.getThreadAccess(t).canRead).map((t) => [t.id, getMaxSeq(t.items)]));
        setThreads((prev) => prev.map((t) => (cur.getThreadAccess(t).canRead ? { ...t, items: markPostsReadForViewer(t.items, cur.viewer) } : t)));
        if (backendConnectedRef.current) void api.apiMarkAllRead(wm).catch(() => {});
      },

      createProject(input) {
        const v = latestRef.current.viewer, id = `proj-${shortHex(5)}`, createdAt = nowTime(), seen = new Set([v]);
        const members = (input.initialMembers ?? []).filter((m) => Boolean(m.address) && !seen.has(m.address) && (seen.add(m.address), true)).map((m) => ({ address: m.address, permission: m.permission, addedAt: createdAt }));
        const newProj: Project = {
          id, name: input.name.trim() || '未命名项目', description: input.description.trim() || `由 ${formatMentionHandle(v)} 管理的共享协作工作区`,
          ...(input.icon ? { icon: input.icon } : {}), ...(input.color ? { color: input.color } : {}), status: 'active', creator: v, createdAt, members,
        };
        setProjects((p) => [newProj, ...p]);
        setWikiByProject((p) => ({ ...p, [id]: [{ slug: 'home', group: '概览与入门', title: `${newProj.name} · Wiki 首页`, body: `# ${newProj.name}\n\n${newProj.description}\n\n- 管理员：${formatMentionHandle(v)}\n`, updatedAt: createdAt, updatedBy: v }] }));
        userNavigatedRef.current = true; setActiveProjectId(id); setCenterView('project'); setNewProjectModalOpenState(false);
        if (backendConnectedRef.current) {
          void api.apiCreateProject({ name: newProj.name, description: newProj.description, ...(input.icon ? { icon: input.icon } : {}), ...(input.color ? { color: input.color } : {}), initialMembers: members.map((m) => ({ address: m.address, permission: m.permission })) })
            .then((res) => {
              if (!res?.project) return;
              const srv = res.project; syncProject(id, srv);
              if (res.wiki) setWikiByProject((p) => { const n = { ...p }; if (id !== srv.id) delete n[id]; n[srv.id] = res.wiki!; return n; });
              if (id !== srv.id) optimisticSwapRef.current = true;
              setActiveProjectId((c) => (c === id ? srv.id : c));
            }).catch(() => {});
        }
        return id;
      },
      renameProject(projectId, name) {
        const proj = withCanManageProject(projectId);
        const cleanName = name.trim();
        if (!proj || !cleanName || cleanName === proj.name) return;
        mapProject(projectId, (p) => ({ ...p, name: cleanName }));
        if (backendConnectedRef.current) void api.apiUpdateProject(projectId, { name: cleanName }).then((srv) => syncProject(projectId, srv)).catch(() => { void refreshBootstrapFromBackend(); });
      },
      updateProjectStyle(projectId, patch) {
        if (!withCanManageProject(projectId)) return;
        setProjects((prev) => updateProjectStyleHelper(prev, projectId, patch));
        if (backendConnectedRef.current) void api.apiUpdateProject(projectId, patch).then((srv) => syncProject(projectId, srv)).catch(() => { void refreshBootstrapFromBackend(); });
      },
      deleteProject(projectId) {
        const cur = latestRef.current, proj = cur.projectsById.get(projectId);
        if (!proj || !canDeleteProjectHelper(proj, cur.viewer, cur.isSiteAdmin)) return;
        const next = deleteProjectFromStateHelper(cur.projects, cur.threads, cur.userThreadDraftsByViewer[cur.viewer] ?? [], projectId);
        setProjects(next.projects); setThreads(next.threads);
        setUserThreadDraftsByViewer((p) => ({ ...p, [cur.viewer]: next.drafts }));
        setWikiByProject((p) => { const c = { ...p }; delete c[projectId]; return c; });
        if ((cur.centerView === 'project' || cur.centerView === 'project-wiki') && cur.activeProjectId === projectId) {
          userNavigatedRef.current = true; setActiveProjectId(UNCATEGORIZED_PROJECT_ID); setWikiDraftMode('view'); setCenterView('project');
        }
        if (backendConnectedRef.current) void api.apiDeleteProject(projectId).catch(() => { void refreshBootstrapFromBackend(); });
      },
      toggleProjectFolderCollapsed(projectId) {
        const v = latestRef.current.viewer;
        setCollapsedProjectsByViewer((prev) => ({ ...prev, [v]: toggleProjectFolderCollapsedHelper(prev[v] ?? {}, projectId) }));
      },
      addProjectMember(projectId, address, permission) {
        const cur = latestRef.current;
        const proj = withCanManageProject(projectId);
        if (!proj || !address || address === proj.creator || !cur.identities.some((i) => i.address === address)) return;
        const addedAt = nowTime();
        mapProject(projectId, (p) => ({
          ...p,
          members: p.members.some((m) => m.address === address)
            ? p.members.map((m) => (m.address === address ? { ...m, permission } : m))
            : [...p.members, { address, permission, addedAt }],
        }));
        appendProjectEvent(projectId, cur.viewer, `授予 ${formatMentionHandle(address)} 在 ${proj.name} 中的${PERM_ZH[permission]}权限`);
        if (backendConnectedRef.current) void api.apiAddProjectMember(projectId, { address, permission }).then((srv) => syncProject(projectId, srv)).catch(() => {});
      },
      updateProjectMemberPermission(projectId, address, permission) {
        const proj = withCanManageProject(projectId);
        if (!proj || !proj.members.some((m) => m.address === address)) return;
        mapProject(projectId, (p) => ({ ...p, members: p.members.map((m) => (m.address === address ? { ...m, permission } : m)) }));
        appendProjectEvent(projectId, latestRef.current.viewer, `将 ${formatMentionHandle(address)} 的项目权限更新为${PERM_ZH[permission]}`);
        if (backendConnectedRef.current) void api.apiUpdateProjectMember(projectId, address, { permission }).then((srv) => syncProject(projectId, srv)).catch(() => {});
      },
      removeProjectMember(projectId, address) {
        const proj = withCanManageProject(projectId);
        if (!proj || address === proj.creator || !proj.members.some((m) => m.address === address)) return;
        mapProject(projectId, (p) => ({ ...p, members: p.members.filter((m) => m.address !== address) }));
        appendProjectEvent(projectId, latestRef.current.viewer, `将 ${formatMentionHandle(address)} 移出项目 ${proj.name}`);
        if (backendConnectedRef.current) void api.apiRemoveProjectMember(projectId, address).catch(() => {});
      },
      updateProjectDescription(projectId, description) {
        if (!withCanManageProject(projectId)) return;
        const clean = description.trim();
        mapProject(projectId, (p) => ({ ...p, description: clean }));
        if (backendConnectedRef.current) void api.apiUpdateProject(projectId, { description: clean }).catch(() => {});
      },
      selectProjectWikiPage(projectId, slug) { setActiveWikiSlugByProject((prev) => ({ ...prev, [projectId]: slug })); setWikiDraftMode('view'); },
      startNewWikiPage(projectId, defaultGroup) {
        const cur = latestRef.current, proj = cur.projectsById.get(projectId);
        if (!proj || !canTalkInProject(proj, cur.viewer)) return;
        setWikiDraftGroup(defaultGroup?.trim() || cur.wikiByProject[projectId]?.[0]?.group || '概览与规范');
        setWikiDraftTitle(''); setWikiDraftBody('# '); setWikiDraftMode('new');
      },
      startEditWikiPage(projectId, slug) {
        const cur = latestRef.current, proj = cur.projectsById.get(projectId);
        if (!proj || !canTalkInProject(proj, cur.viewer)) return;
        const pages = cur.wikiByProject[projectId] ?? [];
        const tp = pages.find((p) => p.slug === (slug ?? cur.activeWikiSlugByProject[projectId] ?? pages[0]?.slug)) ?? pages[0];
        if (!tp) return;
        setActiveWikiSlugByProject((p) => ({ ...p, [projectId]: tp.slug }));
        setWikiDraftGroup(tp.group || '概览与规范'); setWikiDraftTitle(tp.title); setWikiDraftBody(prettifyComposerText(tp.body)); setWikiDraftMode('edit');
      },
      updateWikiDraft(patch) {
        if (patch.group !== undefined) setWikiDraftGroup(patch.group);
        if (patch.title !== undefined) setWikiDraftTitle(patch.title);
        if (patch.body !== undefined) setWikiDraftBody(prettifyComposerText(patch.body));
      },
      cancelWikiPageEdit() { setWikiDraftMode('view'); },
      saveProjectWikiPage(projectId, input) {
        const cur = latestRef.current, proj = cur.projectsById.get(projectId);
        if (!proj || !canTalkInProject(proj, cur.viewer)) return null;
        const group = input.group?.trim() || '概览与规范', title = input.title.trim() || '未命名 Wiki 页面', { body } = input, updatedAt = nowTime();
        const existing = cur.wikiByProject[projectId] ?? [];
        let slugVal = input.originalSlug;
        if (!slugVal) {
          const base = title.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '') || `page-${shortHex(4)}`;
          slugVal = existing.some((p) => p.slug === base) ? `${base}-${shortHex(3)}` : base;
        }
        const s = slugVal;
        setWikiByProject((p) => { const list = p[projectId] ?? []; return { ...p, [projectId]: list.some((x) => x.slug === s) ? list.map((x) => (x.slug === s ? { ...x, group, title, body, updatedAt, updatedBy: cur.viewer } : x)) : [...list, { slug: s, group, title, body, updatedAt, updatedBy: cur.viewer }] }; });
        setActiveWikiSlugByProject((p) => ({ ...p, [projectId]: s })); setWikiDraftMode('view');
        if (backendConnectedRef.current) {
          void (input.originalSlug ? api.apiUpsertWikiPage(projectId, s, { group, title, body }) : api.apiCreateWikiPage(projectId, { slug: s, group, title, body }))
            .then((srv) => {
              if (!srv?.slug) return;
              setWikiByProject((p) => { const list = p[projectId] ?? []; return { ...p, [projectId]: list.some((x) => x.slug === s) ? list.map((x) => (x.slug === s ? srv : x)) : [...list, srv] }; });
              setActiveWikiSlugByProject((p) => ({ ...p, [projectId]: srv.slug }));
            }).catch(() => {});
        }
        return s;
      },
      deleteProjectWikiPage(projectId, slug) {
        const cur = latestRef.current;
        const list = cur.wikiByProject[projectId] ?? [];
        if (!withCanManageProject(projectId) || list.length <= 1) return;
        const nextList = list.filter((p) => p.slug !== slug);
        setWikiByProject((prev) => ({ ...prev, [projectId]: nextList }));
        setActiveWikiSlugByProject((prev) => ({ ...prev, [projectId]: nextList[0]?.slug ?? 'home' }));
        if (backendConnectedRef.current) void api.apiDeleteWikiPage(projectId, slug).catch(() => {});
      },
      moveThreadToProject(threadId, projectId) {
        const cur = latestRef.current;
        const thread = withCanTalk(threadId);
        if (!thread || thread.projectId === projectId) return;
        const nextProj = cur.getProject(projectId);
        if (projectId !== null && (!nextProj || !canTalkInProject(nextProj, cur.viewer, cur.isSiteAdmin))) return;
        setCollapsedProjectsByViewer((prev) => {
          const key = projectId ?? UNCATEGORIZED_PROJECT_ID;
          const map = prev[cur.viewer] ?? {};
          return map[key] ? { ...prev, [cur.viewer]: { ...map, [key]: false } } : prev;
        });
        mapThread(threadId, (t) => ({
          ...t, projectId, pinned: false, pinnedBy: undefined, pinnedAt: undefined, updatedAt: nowTime(),
          items: [...t.items, makeEventItem(cur.viewer, nextProj ? `将话题移入项目「${nextProj.name}」` : '将话题移出项目，转为直接参与者对话')],
        }));
        if (backendConnectedRef.current) {
          void api.apiUpdateThread(threadId, { projectId }).then((srv) => syncThread(threadId, srv)).catch(() => { void refreshBootstrapFromBackend(); });
        }
      },

      createThread(input) {
        const cur = latestRef.current, targetProject = cur.getProject(input.projectId);
        if (input.projectId !== null && (!targetProject || !canTalkInProject(targetProject, cur.viewer))) return null;
        const body = input.prompt.trim();
        if (!body) return null;
        const title = input.title.trim() || deriveThreadTitle(body);
        const nextIid = cur.threads.reduce((m, t) => Math.max(m, t.iid), 0) + 1;
        const id = cur.threadsById.has(`th-${nextIid}`) ? `th-${nextIid}-${shortHex(4)}` : `th-${nextIid}`, createdAt = nowTime();
        const hostSite = cur.identities.find((i) => i.address === cur.viewer)?.site ?? '';
        const baseThread: Thread = { id, iid: nextIid, projectId: input.projectId, hostSite, title, status: 'open', starter: cur.viewer, createdAt, updatedAt: createdAt, summaryAgent: input.summaryAgent, summary: '', summaryUpdatedAt: null, participants: [{ address: cur.viewer, subscribed: true }], items: [] };
        const plan = computeWakePlan(baseThread, body, cur.viewer, cur.identities), mentions = extractMentions(body, cur.identities);
        const participants = [...baseThread.participants], notifiedHumans: string[] = [];
        for (const h of plan.humans) {
          if (h.skipped || (targetProject && !canViewProjectHelper(targetProject, h.address, false))) continue;
          notifiedHumans.push(h.address);
          if (!participants.some((p) => p.address === h.address)) participants.push({ address: h.address, subscribed: true });
        }
        for (const a of plan.agents) if (!a.skipped && !participants.some((p) => p.address === a.address)) participants.push({ address: a.address, subscribed: true, triggerPolicy: 'mention' });
        const post1: ThreadPostItem = { type: 'post', seq: 1, id: `msg-${shortHex(6)}`, author: cur.viewer, createdAt, inReplyTo: null, body, mentions, attachments: [], triggeredRuns: [], unreadFor: notifiedHumans, unhandledMentionFor: notifiedHumans.filter((a) => mentions.includes(a)) };
        setThreads((p) => [{ ...baseThread, participants, items: [post1] }, ...p]);
        userNavigatedRef.current = true; setActiveThreadId(id); setCenterView('thread'); setNewThreadModalOpen(false);
        void api.apiCreateThread(buildCreateThreadWirePayloadHelper({ title, prompt: body, projectId: input.projectId, summaryAgent: input.summaryAgent, spawnAgent: input.spawnAgent }, cur.identities)).then((res) => {
          if (!res?.thread) return;
          const srv = res.thread;
          setThreads((p) => [srv, ...p.filter((t) => t.id !== id && t.id !== srv.id)]);
          if (id !== srv.id) optimisticSwapRef.current = true;
          setActiveThreadId((c) => (c === id ? srv.id : c));
          if (res.files) setFilesByThread((p) => { const n = { ...p }; if (id !== srv.id) delete n[id]; n[srv.id] = res.files!; return n; });
          if (res.git) setGitByThread((p) => { const n = { ...p }; if (id !== srv.id) delete n[id]; n[srv.id] = res.git!; return n; });
          if (input.spawnAgent) void refreshBootstrapFromBackend();
        }).catch(() => {});
        return id;
      },
      toggleThreadPinned(threadId) {
        const cur = latestRef.current, thread = cur.threadsById.get(threadId);
        if (!thread || !cur.canPinThread(thread)) return;
        const next = !thread.pinned;
        mapThread(threadId, (t) => ({ ...t, pinned: next, pinnedBy: next ? cur.viewer : undefined, pinnedAt: next ? nowTime() : undefined, items: [...t.items, makeEventItem(cur.viewer, `${next ? '置顶' : '取消置顶'}了话题 #${t.iid}`)] }));
        if (backendConnectedRef.current) void (next ? api.apiPinThread(threadId) : api.apiUnpinThread(threadId)).then((srv) => syncThread(threadId, srv)).catch(() => {});
      },
      toggleUserThreadPinned(threadId) {
        const cur = latestRef.current, thread = cur.threadsById.get(threadId);
        if (!thread || !cur.getThreadAccess(thread).canRead) return;
        const wasPinned = isThreadUserPinnedHelper(cur.userPinnedByViewer, cur.viewer, threadId);
        setUserPinnedByViewer((p) => ({ ...p, [cur.viewer]: toggleUserPinnedListHelper(p[cur.viewer] ?? [], threadId) }));
        if (backendConnectedRef.current) void (wasPinned ? api.apiUnpinUserThread(threadId) : api.apiPinUserThread(threadId)).catch(() => {});
      },
      toggleUserThreadArchived(threadId) {
        const cur = latestRef.current, thread = cur.threadsById.get(threadId);
        if (!thread || !cur.getThreadAccess(thread).canRead) return;
        const prevList = cur.userArchivedByViewer[cur.viewer] ?? [], wasArchived = prevList.includes(threadId);
        const nextList = wasArchived ? prevList.filter((id) => id !== threadId) : [threadId, ...prevList];
        setUserArchivedByViewer((p) => ({ ...p, [cur.viewer]: nextList }));
        if (!wasArchived && cur.centerView === 'thread' && cur.activeThreadId === threadId) {
          const archivedSet = new Set(nextList);
          const nextVisible = cur.threads.find((t) => t.id !== threadId && !archivedSet.has(t.id) && cur.getThreadAccess(t).canRead);
          userNavigatedRef.current = true;
          if (nextVisible) { setActiveThreadId(nextVisible.id); setCenterView('thread'); } else { setCenterView('dashboard'); setActiveProjectId(null); }
        }
        if (backendConnectedRef.current) {
          pendingArchiveOpsRef.current += 1;
          void (wasArchived ? api.apiUnarchiveUserThread(threadId) : api.apiArchiveUserThread(threadId)).catch(() => {}).finally(() => {
            pendingArchiveOpsRef.current = Math.max(0, pendingArchiveOpsRef.current - 1);
            if (pendingArchiveOpsRef.current === 0) void refreshBootstrapFromBackend();
          });
        }
      },
      setArchivedThreadsOpen(open) { setArchivedThreadsOpenState(open); if (open) setIdentityPopoverState(null); },
      toggleThreadStatus(threadId) {
        const thread = withCanTalk(threadId);
        if (!thread) return;
        const nextStatus = thread.status === 'open' ? 'closed' : 'open';
        mapThread(threadId, (t) => ({
          ...t, status: nextStatus, updatedAt: nowTime(),
          items: [...t.items, makeEventItem(latestRef.current.viewer, `${nextStatus === 'closed' ? '关闭' : '重新开启'}了话题 #${t.iid}`)],
        }));
        if (backendConnectedRef.current) void api.apiUpdateThread(threadId, { status: nextStatus }).then((srv) => syncThread(threadId, srv)).catch(() => {});
      },
      setThreadSummaryAgent(threadId, agentAddress) {
        if (!withCanTalk(threadId)) return;
        mapThread(threadId, (t) => ({
          ...t, summaryAgent: agentAddress,
          items: [...t.items, makeEventItem(latestRef.current.viewer, agentAddress ? `将话题摘要智能体设为 ${formatMentionHandle(agentAddress)}` : '将话题摘要切换为自动跟随活跃会话 (/btw)')],
        }));
        if (backendConnectedRef.current) void api.apiSetThreadSummaryAgent(threadId, agentAddress).then((srv) => syncThread(threadId, srv)).catch(() => {});
      },
      refreshThreadSummary(threadId) {
        if (!withCanTalk(threadId)) return;
        void api.apiRefreshThreadSummary(threadId).then((srv) => syncThread(threadId, srv)).catch(() => {});
      },
      updateThreadSummaryManual(threadId, summary) {
        if (!withCanTalk(threadId)) return;
        const trimmed = summary.trim();
        mapThread(threadId, (t) => ({ ...t, summary: trimmed, summaryUpdatedAt: trimmed ? nowTime() : null, summaryPostSeq: trimmed ? getMaxSeq(t.items) : 0 }));
        if (backendConnectedRef.current) void api.apiUpdateThreadSummary(threadId, trimmed).then((srv) => syncThread(threadId, srv)).catch(() => {});
      },
      setViewerThreadSubscribed(threadId, subscribed) {
        const cur = latestRef.current;
        const thread = cur.threadsById.get(threadId);
        if (!thread || !cur.getThreadAccess(thread).canRead) return;
        mapThread(threadId, (t) => ({
          ...t,
          participants: t.participants.some((p) => p.address === cur.viewer)
            ? t.participants.map((p) => (p.address === cur.viewer ? { ...p, subscribed } : p))
            : [...t.participants, { address: cur.viewer, subscribed }],
          items: [...t.items, makeEventItem(cur.viewer, subscribed ? '订阅了该话题' : '取消订阅该话题')],
        }));
        if (backendConnectedRef.current) {
          void (subscribed ? api.apiUpsertThreadParticipant(threadId, cur.viewer, { subscribed: true }) : api.apiRemoveThreadParticipant(threadId, cur.viewer)).catch(() => {});
        }
      },
      setAgentTriggerPolicy(threadId, address, policy) {
        if (!withCanTalk(threadId)) return;
        mapThread(threadId, (t) => ({
          ...t,
          participants: t.participants.some((p) => p.address === address)
            ? t.participants.map((p) => (p.address !== address ? p : policy === 'unsub' ? { ...p, subscribed: false } : { ...p, subscribed: true, triggerPolicy: policy }))
            : policy === 'unsub' ? t.participants : [...t.participants, { address, subscribed: true, triggerPolicy: policy }],
          items: [...t.items, makeEventItem(latestRef.current.viewer, policy === 'unsub' ? `取消了 ${formatMentionHandle(address)} 的订阅` : `将 ${formatMentionHandle(address)} 的触发策略更改为 ${policy}`)],
        }));
        if (backendConnectedRef.current) void (policy === 'unsub' ? api.apiRemoveThreadParticipant(threadId, address) : api.apiUpsertThreadParticipant(threadId, address, { subscribed: true, triggerPolicy: policy })).catch(() => {});
      },
      unsubscribeParticipant(threadId, address) {
        const cur = latestRef.current, thread = cur.threadsById.get(threadId);
        if (!thread || (address === cur.viewer ? !cur.getThreadAccess(thread).canRead : !cur.getThreadAccess(thread).canTalk)) return;
        mapThread(threadId, (t) => ({ ...t, participants: t.participants.map((p) => (p.address === address ? { ...p, subscribed: false } : p)), items: [...t.items, makeEventItem(cur.viewer, `取消了 ${formatMentionHandle(address)} 的订阅`)] }));
        if (backendConnectedRef.current) void api.apiRemoveThreadParticipant(threadId, address).catch(() => {});
      },

      setComposerDraft(threadId, draft) {
        const nextVal = prettifyComposerText(draft);
        setComposerDraftByThread((prev) => (prev[threadId] === nextVal ? prev : { ...prev, [threadId]: nextVal }));
      },
      insertTextIntoComposer(threadId, snippet) {
        if (!snippet) return;
        setComposerDraftByThread((prev) => {
          const cur = prev[threadId] ?? '';
          const clean = prettifyComposerText(snippet);
          const sep = cur.length === 0 || /[\s\n]$/.test(cur) ? '' : ' ';
          return { ...prev, [threadId]: prettifyComposerText(`${cur}${sep}${clean}`) };
        });
      },
      addComposerAttachment(threadId, attachment) {
        setComposerAttachmentsByThread((prev) => {
          const existing = prev[threadId] ?? [];
          return existing.some((a) => a.uri === attachment.uri) ? prev : { ...prev, [threadId]: [...existing, attachment] };
        });
      },
      removeComposerAttachment(threadId, uri) {
        setComposerAttachmentsByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).filter((a) => a.uri !== uri) }));
      },
      setReplyTarget(threadId, target) {
        const normalized = target ? { ...target, pingAuthor: target.pingAuthor ?? target.author !== latestRef.current.viewer } : null;
        setReplyTargetByThread((prev) => ({ ...prev, [threadId]: normalized }));
        if (normalized) setComposerQuotesByThread((prev) => ((prev[threadId]?.length ?? 0) > 0 ? { ...prev, [threadId]: [] } : prev));
      },
      addComposerQuote(threadId, item, inlineFormattedBlock) {
        const cleanExcerpt = item.excerpt.trim();
        if (!cleanExcerpt) return;
        const mode = latestRef.current.composerQuoteModeByThread[threadId] ?? 'stacked';
        setReplyTargetByThread((p) => (p[threadId] ? { ...p, [threadId]: null } : p));
        setComposerQuotesByThread((p) => { const ex = p[threadId] ?? []; return ex.some((q) => q.seq === item.seq && q.excerpt === cleanExcerpt) ? p : { ...p, [threadId]: [...ex, { id: `q-${item.seq}-${shortHex(4)}`, seq: item.seq, author: item.author, excerpt: cleanExcerpt }] }; });
        if (mode === 'inline') {
          const block = inlineFormattedBlock ?? `${formatStructuredQuoteBlock(item)}\n\n`;
          setComposerDraftByThread((p) => { const c = p[threadId] ?? ''; return { ...p, [threadId]: `${c}${c.length === 0 || /\n\n$/.test(c) ? '' : /\n$/.test(c) ? '\n' : '\n\n'}${block}` }; });
        }
      },
      removeComposerQuote(threadId, quoteId) { setComposerQuotesByThread((p) => ({ ...p, [threadId]: (p[threadId] ?? []).filter((q) => q.id !== quoteId) })); },
      clearComposerQuotes(threadId) { setComposerQuotesByThread((p) => ({ ...p, [threadId]: [] })); },
      setComposerQuoteMode(threadId, mode, formatBlock) {
        setComposerQuoteModeByThread((p) => ({ ...p, [threadId]: mode }));
        const pending = mode === 'inline' ? (latestRef.current.composerQuotesByThread[threadId] ?? []) : [];
        if (pending.length > 0) {
          setComposerDraftByThread((p) => {
            let cur = p[threadId] ?? '';
            for (const q of pending) if (!cur.includes(`(#${q.seq})`)) cur = `${cur}${cur.length === 0 || /\n\n$/.test(cur) ? '' : /\n$/.test(cur) ? '\n' : '\n\n'}${formatBlock ? formatBlock(q) : formatStructuredQuoteBlock(q)}\n\n`;
            return { ...p, [threadId]: cur };
          });
        }
      },
      toggleSkipWakeTarget(threadId, address) {
        setSkippedWakeByThread((prev) => ({ ...prev, [threadId]: { ...(prev[threadId] ?? {}), [address]: !prev[threadId]?.[address] } }));
      },
      restoreAllWakeTargets(threadId) { setSkippedWakeByThread((prev) => ({ ...prev, [threadId]: {} })); },
      submitPost(threadId, override) {
        const cur = latestRef.current, thread = cur.threadsById.get(threadId);
        if (!thread) return false;
        const access = cur.getThreadAccess(thread);
        if (!access.canTalk) return false;
        const isDirect = override !== undefined && typeof override.body === 'string', forceSilent = Boolean(override?.silent);
        const pendingQuotes = isDirect ? [] : (cur.composerQuotesByThread[threadId] ?? []);
        const quoteMode = cur.composerQuoteModeByThread[threadId] ?? 'stacked';
        const draftInput = isDirect ? override.body!.trim() : (cur.composerDraftByThread[threadId] ?? '').trim();
        const attachments = isDirect ? [] : (cur.composerAttachmentsByThread[threadId] ?? []);
        if (!draftInput && pendingQuotes.length === 0 && attachments.length === 0) return false;

        const replyTarget = isDirect ? null : (cur.replyTargetByThread[threadId] ?? null);
        let rawDraft = draftInput;
        if (!isDirect && pendingQuotes.length > 0 && quoteMode === 'stacked') {
          const stacked = pendingQuotes.map((q) => formatStructuredQuoteBlock(q)).join('\n\n');
          rawDraft = draftInput ? `${stacked}\n\n${draftInput}` : stacked;
        }
        const effectiveSkipped: Record<string, boolean> = { ...(isDirect ? undefined : cur.skippedWakeByThread[threadId]) };
        if (!isDirect && pendingQuotes.length === 0 && replyTarget && replyTarget.author !== cur.viewer) {
          if (!forceSilent && (replyTarget.pingAuthor ?? true)) {
            const probe = computeWakePlan(thread, rawDraft, cur.viewer, cur.identities, effectiveSkipped);
            if (!probe.agents.some((a) => a.address === replyTarget.author) && !probe.humans.some((h) => h.address === replyTarget.author)) {
              const handle = formatMentionHandle(replyTarget.author);
              rawDraft = rawDraft ? `${handle} ${rawDraft}` : handle;
            }
          } else effectiveSkipped[replyTarget.author] = true;
        }
        const plan = computeWakePlan(thread, rawDraft, cur.viewer, cur.identities, effectiveSkipped), mentions = extractMentions(rawDraft, cur.identities);
        const resolvedInReplyTo = isDirect ? (override.inReplyTo ?? null) : replyTarget ? replyTarget.seq : pendingQuotes[0]?.seq ?? null;
        const nextSeq = getMaxSeq(thread.items) + 1, createdAt = nowTime();
        const activeHumans = forceSilent ? [] : plan.humans.filter((h) => !h.skipped), activeAgents = forceSilent ? [] : plan.agents.filter((a) => !a.skipped);
        const skippedAll = Array.from(new Set([
          ...(forceSilent ? [...plan.agents, ...plan.humans].map((e) => e.address) : [...plan.agents, ...plan.humans].filter((e) => e.skipped).map((e) => e.address)),
          ...Object.entries(effectiveSkipped).filter(([, s]) => s).map(([a]) => a),
        ]));
        const unreadFor: string[] = [], unhandledMentionFor: string[] = [], extraEvents: ThreadEventItem[] = [], nextParticipants = [...thread.participants];
        const ensureHumanSub = (addr: string) => {
          const idx = nextParticipants.findIndex((p) => p.address === addr);
          if (idx === -1) { nextParticipants.push({ address: addr, subscribed: true }); return true; }
          if (!nextParticipants[idx]!.subscribed) { nextParticipants[idx] = { ...nextParticipants[idx]!, subscribed: true }; return true; }
          return false;
        };
        if (ensureHumanSub(cur.viewer)) extraEvents.push(makeEventItem(cur.viewer, '加入并订阅了该话题'));
        for (const h of activeHumans) {
          if (access.project && !canViewProjectHelper(access.project, h.address, false)) {
            if (h.reason === 'mention') extraEvents.push(makeEventItem('system', `无法通知 ${formatMentionHandle(h.address)}（非项目成员）`));
            continue;
          }
          unreadFor.push(h.address);
          if (h.reason === 'mention') {
            unhandledMentionFor.push(h.address);
            if (ensureHumanSub(h.address)) extraEvents.push(makeEventItem(cur.viewer, `提及并订阅了 ${formatMentionHandle(h.address)}`));
          }
        }
        for (const a of activeAgents) {
          if (a.reason !== 'mention') continue;
          const idx = nextParticipants.findIndex((p) => p.address === a.address);
          if (idx === -1) { nextParticipants.push({ address: a.address, subscribed: true, triggerPolicy: 'mention' }); extraEvents.push(makeEventItem(cur.viewer, `自动订阅了 ${formatMentionHandle(a.address)}（策略：mention）`)); }
          else if (!nextParticipants[idx]!.subscribed) nextParticipants[idx] = { ...nextParticipants[idx]!, subscribed: true, triggerPolicy: nextParticipants[idx]!.triggerPolicy ?? 'mention' };
        }
        if (skippedAll.length > 0) extraEvents.push(makeEventItem(cur.viewer, `在 #${nextSeq} 中跳过了唤醒：${skippedAll.map(formatMentionHandle).join('、')}`));
        const newPost: ThreadPostItem = { type: 'post', seq: nextSeq, id: `msg-${shortHex(6)}`, author: cur.viewer, createdAt, inReplyTo: resolvedInReplyTo, body: rawDraft, mentions, attachments, triggeredRuns: [], unreadFor, unhandledMentionFor };
        mapThread(threadId, (t) => ({
          ...t, updatedAt: createdAt, participants: nextParticipants,
          items: [...markPostsReadForViewer(t.items, cur.viewer).map((item) => (item.type === 'post' && item.unhandledMentionFor?.includes(cur.viewer) ? { ...item, unhandledMentionFor: item.unhandledMentionFor.filter((a) => a !== cur.viewer) } : item)), newPost, ...extraEvents],
        }));
        if (!isDirect) {
          setComposerDraftByThread((p) => ({ ...p, [threadId]: '' })); setComposerAttachmentsByThread((p) => ({ ...p, [threadId]: [] }));
          setReplyTargetByThread((p) => ({ ...p, [threadId]: null })); setComposerQuotesByThread((p) => ({ ...p, [threadId]: [] }));
          setSkippedWakeByThread((p) => ({ ...p, [threadId]: {} }));
        }
        void api.apiCreatePost(threadId, buildCreatePostWirePayloadHelper({ body: rawDraft, inReplyTo: resolvedInReplyTo, attachments, skippedTargets: skippedAll }, cur.identities)).then((res) => {
          if (res?.thread?.id) setThreads((p) => p.map((t) => (t.id === threadId ? mergeThreadPreservingLiveRuns(t, res.thread!) : t)));
          if (res?.holds?.length) setMailHolds((p) => { const seen = new Set(p.map((h) => h.id)); const added = res.holds!.filter((h) => !seen.has(h.id)); return added.length ? [...p, ...added] : p; });
        }).catch(() => {});
        return true;
      },
      steerAgentRun(threadId, runId, instruction) {
        const trimmed = instruction.trim();
        if (!trimmed || !withCanTalk(threadId)) return;
        const v = latestRef.current.viewer;
        mapThread(threadId, (t) => ({ ...t, items: t.items.map((item) => (item.type === 'run' && item.runId === runId && item.status === 'running' ? { ...item, streamPreview: `由 ${formatMentionHandle(v)} 实时引导：${trimmed}`, events: [...item.events, { time: nowTime(), kind: 'mail', label: 'steer_directive', detail: `${formatMentionHandle(v)}：${trimmed}` }] } : item)) }));
        if (backendConnectedRef.current) void api.apiSteerStudioRun(threadId, runId, trimmed).catch(() => {});
      },
      cancelAgentRun(threadId, runId) {
        if (!withCanTalk(threadId)) return;
        const v = latestRef.current.viewer;
        mapThread(threadId, (t) => {
          let agent: string | null = null;
          const next = t.items.map((it) => (it.type === 'run' && it.runId === runId && it.status === 'running' ? ((agent = it.agent), { ...it, status: 'cancelled' as const, deliveryStage: undefined, duration: '已取消', streamPreview: undefined }) : it));
          return agent ? { ...t, items: [...next, makeEventItem(v, `取消了运行 ${runId} (${formatMentionHandle(agent)})`)] } : t;
        });
        if (backendConnectedRef.current) void api.apiCancelStudioRun(threadId, runId).catch(() => {});
      },
      reconcileAgentRun(threadId, runId, outcome, summary) {
        if (withCanTalk(threadId)) void api.apiReconcileStudioRun(threadId, runId, outcome, summary).then(() => refreshBootstrapFromBackend()).catch(() => {});
      },
      hydrateRunFrames(threadId, runId) {
        if (!backendConnectedRef.current) return;
        const findRun = () => latestRef.current.threadsById.get(threadId)?.items.find((item): item is ThreadRunItem => item.type === 'run' && item.runId === runId);
        const run = findRun();
        if (!run?.turnId) return;
        const { turnId, attemptId } = run;
        frameRequests.enqueue(`${turnId}:${attemptId ?? ''}`, async (signal) => {
          const latest = findRun();
          if (latest?.turnId !== turnId || latest.attemptId !== attemptId || (latest !== run && !needsRunFrames(latest))) return;
          let res;
          try { res = await api.apiGetTurnFrames(turnId, { attemptId, afterSeq: contiguousFrameSeq(latest.rawFrames), signal }); }
          catch (error) { if (error instanceof api.ApiError && [401, 403, 404].includes(error.status)) return; throw error; }
          if (signal.aborted || res.turn_id !== turnId || !res.frames.length) return;
          const frames = res.frames.map((f) => ({ frameSeq: f.frame_seq, rawJson: f.raw_json, createdAt: f.created_at }));
          mapThread(threadId, (t) => ({ ...t, items: t.items.map((it) => (it.type === 'run' && it.runId === runId && it.attemptId === attemptId ? mergeRunFrames(it, { turnId, attemptId: res.attempt_id, lastFrameSeq: res.last_frame_seq, frames }) : it)) }));
        });
      },

      canDecideMailHold(hold, viewerAddr) {
        const cur = latestRef.current, target = viewerAddr ?? cur.viewer;
        if (hold.status !== 'pending') return false;
        if (cur.isSiteAdmin) return true;
        if (hold.approvers?.length) return hold.approvers.some((a) => sameIdentity(a, target));
        const thread = hold.threadId ? cur.threadsById.get(hold.threadId) : undefined;
        return Boolean(thread && cur.getThreadAccess(thread, target).canTalk);
      },
      async decideMailGateHold(holdId, action, grantPolicy, options): Promise<MailGateDecisionResult> {
        const cur = latestRef.current, hold = cur.mailHolds.find((h) => h.id === holdId);
        if (!hold || !apiObj.canDecideMailHold(hold, cur.viewer)) return { ok: false, error: 'Unauthorized or hold not found' };
        if (!hold.threadId || !cur.threadsById.has(hold.threadId)) return { ok: false, error: 'Thread not found' };
        try {
          const res = await api.apiDecideStudioHold(holdId, {
            action, revision: hold.revision, content_hash: hold.contentHash, recipients_hash: hold.recipientsHash, attachments_hash: hold.attachmentsHash,
            grant_policy: grantPolicy ?? null, confirm_ancestor_approval: options?.confirmAncestorApproval ?? false,
            confirmed_ancestor_holds: options?.confirmedAncestorHolds ?? [], confirm_rejected_ancestors: options?.confirmRejectedAncestors ?? false,
          });
          if (res?.hold?.id) setMailHolds((p) => p.map((h) => (h.id === holdId ? res.hold! : h)));
          if (res?.thread?.id) syncThread(res.thread.id, res.thread);
          void refreshBootstrapFromBackend();
          return { ok: true };
        } catch (err) {
          if (err instanceof api.ApiError && err.status === 409 && isAncestorHoldWarningDetails(err.details)) return { ok: false, conflict: err.details };
          return { ok: false, error: errMessage(err, 'Hold decision failed') };
        }
      },
      setSenderPaused(agentAddress, paused, reason = '人工暂停外发') {
        setMailGatePolicy((prev) => ({ ...prev, pausedSenders: { ...prev.pausedSenders, [agentAddress]: { paused, reason } } }));
        if (backendConnectedRef.current) void (paused ? api.apiPauseGateSender(agentAddress, reason) : api.apiResumeGateSender(agentAddress)).catch(() => {});
      },
      setTargetInboundHold(agentAddress, holdInbound) {
        setMailGatePolicy((prev) => ({ ...prev, inboundHoldTargets: { ...prev.inboundHoldTargets, [agentAddress]: holdInbound } }));
        if (backendConnectedRef.current) void api.apiSetInboundGatePolicy(agentAddress, holdInbound).catch(() => {});
      },
      setGateCrossSite(enabled) {
        setMailGatePolicy((prev) => ({ ...prev, gateCrossSite: enabled }));
        if (backendConnectedRef.current) {
          void api.apiUpdateGatePolicy({ gateCrossSite: enabled }).then((srv) => setMailGatePolicy(srv)).catch(() => { void refreshBootstrapFromBackend(); });
        }
      },
      loadThreadWorkspace,

      openThreadInfoPanel() { setRightPanelOpen(true); setRightPanelMode('info'); },
      openStudioEditorAlone(threadId) {
        const cur = latestRef.current;
        setRightPanelOpen(true); setRightPanelMode('editor'); setFileBrowserOpenState(true);
        void loadThreadWorkspace(threadId);
        const files = cur.filesByThread[threadId] ?? [];
        if (!(cur.openTabsByThread[threadId]?.length) || !cur.activeFileByThread[threadId]) {
          const pref = files.find((f) => !f.path.startsWith('.chobits/')) ?? files[0];
          if (pref) {
            setOpenTabsByThread((p) => ((p[threadId] ?? []).includes(pref.path) ? p : { ...p, [threadId]: [...(p[threadId] ?? []), pref.path] }));
            setActiveFileByThread((p) => ({ ...p, [threadId]: pref.path }));
          }
        }
      },
      toggleRightPanelMode(mode, threadId) {
        const cur = latestRef.current;
        if (cur.rightPanelOpen && cur.rightPanelMode === mode) { setRightPanelOpen(false); return; }
        if (mode === 'editor' && threadId) { apiObj.openStudioEditorAlone(threadId); return; }
        setRightPanelOpen(true); setRightPanelMode(mode);
      },
      openWorkspaceFile(threadId, filePath, options) {
        const cur = latestRef.current, cleanPath = parseFileLink(filePath).path.replace(/^chobits-file:\/\//i, '').replace(/^\/+|\/+$/g, '');
        if (!cleanPath) return;
        const repoHead = cur.gitByThread[threadId]?.headFiles;
        const inHead = Boolean(repoHead && Object.prototype.hasOwnProperty.call(repoHead, cleanPath));
        setFilesByThread((p) => { const list = p[threadId] ?? []; return list.some((f) => f.path === cleanPath) || inHead ? p : { ...p, [threadId]: [...list, { path: cleanPath, content: '', savedContent: '', updatedAt: nowTime() }] }; });
        const asPreview = options?.preview === true;
        setOpenTabsByThread((p) => {
          const list = p[threadId] ?? [];
          if (list.includes(cleanPath)) return p;
          const curPrev = cur.previewTabByThread[threadId] ?? null;
          return { ...p, [threadId]: asPreview && curPrev && list.includes(curPrev) ? list.map((x) => (x === curPrev ? cleanPath : x)) : [...list, cleanPath] };
        });
        setPreviewTabByThread((p) => {
          const curPrev = p[threadId] ?? null;
          return asPreview ? (curPrev === cleanPath || !cur.openTabsByThread[threadId]?.includes(cleanPath) ? { ...p, [threadId]: cleanPath } : p) : (curPrev === cleanPath ? { ...p, [threadId]: null } : p);
        });
        if (options?.compare !== undefined) setCompareFileByThread((p) => ({ ...p, [threadId]: { ...(p[threadId] ?? {}), [cleanPath]: options.compare === true } }));
        setActiveFileByThread((p) => ({ ...p, [threadId]: cleanPath })); setRightPanelOpen(true); setRightPanelMode('editor');
        void loadThreadWorkspace(threadId);
      },
      openAttachmentInEditor(threadId, filePath) {
        const cleanPath = parseFileLink(filePath).path.replace(/^chobits-file:\/\//i, '').replace(/^\/+/, '');
        if (!cleanPath) return;
        setFilesByThread((p) => ((p[threadId] ?? []).some((f) => f.path === cleanPath) ? p : { ...p, [threadId]: [...(p[threadId] ?? []), { path: cleanPath, content: '', savedContent: '', updatedAt: nowTime() }] }));
        userNavigatedRef.current = true; setActiveThreadId(threadId); setCenterView('thread'); setActiveProjectId(null);
        apiObj.openWorkspaceFile(threadId, cleanPath, { preview: false });
        void loadThreadWorkspace(threadId, true);
      },
      toggleFileBrowser() { setFileBrowserOpenState((p) => !p); },
      setFileBrowserOpen: setFileBrowserOpenState,
      pinEditorTab(threadId, filePath) { setPreviewTabByThread((p) => (p[threadId] === filePath ? { ...p, [threadId]: null } : p)); },
      reorderEditorTabs(threadId, key, toIndex) {
        setOpenTabsByThread((p) => {
          const cur = p[threadId] ?? [], from = cur.indexOf(key);
          if (from < 0) return p;
          const next = cur.slice(); next.splice(from, 1); next.splice(Math.max(0, Math.min(next.length, toIndex)), 0, key);
          return { ...p, [threadId]: next };
        });
      },
      closeEditorTabs(threadId, filePaths) {
        if (!filePaths.length) return;
        const closing = new Set(filePaths);
        setOpenTabsByThread((p) => {
          const cur = p[threadId] ?? [], next = cur.filter((x) => !closing.has(x));
          setActiveFileByThread((pa) => {
            const active = pa[threadId];
            if (!active || !closing.has(active)) return pa;
            return { ...pa, [threadId]: next[Math.min(Math.max(0, cur.indexOf(active) - 1), next.length - 1)] ?? next[0] ?? null };
          });
          return { ...p, [threadId]: next };
        });
        setPreviewTabByThread((p) => (p[threadId] && closing.has(p[threadId]!) ? { ...p, [threadId]: null } : p));
      },
      closeEditorTab(threadId, filePath) { apiObj.closeEditorTabs(threadId, [filePath]); },
      updateWorkspaceFileContent(threadId, filePath, content) {
        if (!withCanTalk(threadId)) return;
        setFilesByThread((prev) => {
          const list = prev[threadId] ?? [];
          return list.some((f) => f.path === filePath) ? { ...prev, [threadId]: list.map((f) => (f.path === filePath ? { ...f, content } : f)) } : prev;
        });
        setPreviewTabByThread((prev) => (prev[threadId] === filePath ? { ...prev, [threadId]: null } : prev));
      },
      saveWorkspaceFile(threadId, filePath) {
        if (!withCanTalk(threadId)) return;
        const target = (latestRef.current.filesByThread[threadId] ?? []).find((f) => f.path === filePath);
        setFilesByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).map((f) => (f.path === filePath ? { ...f, savedContent: f.content, updatedAt: nowTime() } : f)) }));
        if (backendConnectedRef.current && target) void api.apiPutWorkspaceFile(threadId, filePath, target.content).then(() => loadThreadWorkspace(threadId, true)).catch(() => {});
      },
      createWorkspaceFile(threadId, filePath, initialContent) {
        const clean = stripSlashes(filePath);
        if (!withCanTalk(threadId) || !clean) return false;
        const exists = (latestRef.current.filesByThread[threadId] ?? []).some((f) => f.path === clean);
        if (!exists) {
          const content = initialContent ?? '';
          setFilesByThread((prev) => ({ ...prev, [threadId]: [...(prev[threadId] ?? []), { path: clean, content, savedContent: content, updatedAt: nowTime() }] }));
          if (backendConnectedRef.current) void api.apiPutWorkspaceFile(threadId, clean, content).then(() => loadThreadWorkspace(threadId, true)).catch(() => {});
        }
        apiObj.openWorkspaceFile(threadId, clean, { preview: false });
        return !exists;
      },
      createWorkspaceFolder(threadId, folderPath) {
        const clean = stripSlashes(folderPath);
        if (!withCanTalk(threadId) || !clean) return false;
        setFoldersByThread((prev) => { const list = prev[threadId] ?? []; return list.includes(clean) ? prev : { ...prev, [threadId]: [...list, clean] }; });
        if (backendConnectedRef.current) void api.apiCreateWorkspaceFolder(threadId, clean).then(() => loadThreadWorkspace(threadId, true)).catch(() => {});
        return true;
      },
      renameWorkspaceEntry(threadId, fromPath, toPath) {
        const from = stripSlashes(fromPath), to = stripSlashes(toPath);
        if (!withCanTalk(threadId) || !from || !to || from === to) return false;
        const existingFiles = latestRef.current.filesByThread[threadId] ?? [];
        if (existingFiles.some((f) => f.path === to || (f.path.startsWith(`${to}/`) && !f.path.startsWith(`${from}/`)))) return false;
        const remap = (p: string) => (p === from ? to : p.startsWith(`${from}/`) ? `${to}${p.slice(from.length)}` : p);
        setFilesByThread((p) => ({ ...p, [threadId]: (p[threadId] ?? []).map((f) => { const n = remap(f.path); return n === f.path ? f : { ...f, path: n, updatedAt: nowTime() }; }) }));
        setFoldersByThread((p) => (p[threadId]?.length ? { ...p, [threadId]: p[threadId]!.map(remap) } : p));
        setGitByThread((p) => {
          const repo = p[threadId];
          if (!repo) return p;
          const nextRenamed = { ...(repo.renamedFrom ?? {}) };
          for (const f of existingFiles) {
            const n = remap(f.path);
            if (n !== f.path) { const orig = nextRenamed[f.path] ?? (repo.headFiles[f.path] !== undefined ? f.path : undefined); delete nextRenamed[f.path]; if (orig && orig !== n) nextRenamed[n] = orig; }
          }
          return { ...p, [threadId]: { ...repo, renamedFrom: nextRenamed } };
        });
        setOpenTabsByThread((p) => (p[threadId] ? { ...p, [threadId]: p[threadId]!.map(remap) } : p));
        setActiveFileByThread((p) => { const c = p[threadId]; return c && remap(c) !== c ? { ...p, [threadId]: remap(c) } : p; });
        setPreviewTabByThread((p) => { const c = p[threadId]; return c && remap(c) !== c ? { ...p, [threadId]: remap(c) } : p; });
        if (backendConnectedRef.current) void api.apiRenameWorkspaceEntry(threadId, from, to).then(() => loadThreadWorkspace(threadId, true)).catch(() => {});
        return true;
      },
      deleteWorkspaceEntries(threadId, paths) {
        const targets = paths.map(stripSlashes).filter(Boolean);
        if (!withCanTalk(threadId) || !targets.length) return false;
        const matches = (c: string) => targets.some((t) => c === t || c.startsWith(`${t}/`));
        const removed = (latestRef.current.filesByThread[threadId] ?? []).filter((f) => matches(f.path)).map((f) => f.path);
        setFilesByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).filter((f) => !matches(f.path)) }));
        setFoldersByThread((prev) => ({ ...prev, [threadId]: (prev[threadId] ?? []).filter((d) => !matches(d)) }));
        if (removed.length) apiObj.closeEditorTabs(threadId, removed);
        if (backendConnectedRef.current) void api.apiDeleteWorkspaceEntries(threadId, targets).then(() => loadThreadWorkspace(threadId, true)).catch(() => {});
        return true;
      },
      setEditorWordWrap(wrap) { setEditorWordWrapState(wrap); if (backendConnectedRef.current) void api.apiUpdatePreferences({ editorWordWrap: wrap }).catch(() => {}); },
      setCompareSideBySide(sideBySide) { setCompareSideBySideState(sideBySide); if (backendConnectedRef.current) void api.apiUpdatePreferences({ compareSideBySide: sideBySide }).catch(() => {}); },
      setFileCompareMode(threadId, filePath, comparing) { setCompareFileByThread((prev) => ({ ...prev, [threadId]: { ...(prev[threadId] ?? {}), [filePath]: comparing } })); },
      setFileLanguageOverride(threadId, filePath, languageId) { setLanguageOverridesByThread((p) => { const m = { ...(p[threadId] ?? {}) }; if (languageId === undefined) delete m[filePath]; else m[filePath] = languageId; return { ...p, [threadId]: m }; }); },
      setFileMarkdownPreview(threadId, filePath, previewing) { setMarkdownPreviewByThread((p) => ({ ...p, [threadId]: { ...(p[threadId] ?? {}), [filePath]: previewing } })); },
      requestRevealInFiles(threadId, filePath) {
        const clean = filePath.trim().replace(/^\/+/, '');
        if (!clean) return;
        setFileBrowserOpenState(true); setRightPanelOpen(true); setRightPanelMode('editor'); void loadThreadWorkspace(threadId);
        setRevealFileRequest((p) => ({ threadId, path: clean, nonce: (p?.nonce ?? 0) + 1 }));
      },
      grantResourceShare(resourceAddress, granteeAddress) {
        const cur = latestRef.current;
        if (!getSameSiteShareTargetsHelper(cur.identities, cur.viewer).some((t) => t.address === granteeAddress) || cur.resourceShares.some((s) => s.resourceAddress === resourceAddress && s.granteeAddress === granteeAddress)) return;
        const tempId = `share-${shortHex(6)}`, createdAt = nowTime();
        setResourceShares((p) => [...p, { id: tempId, resourceAddress, grantorAddress: cur.viewer, granteeAddress, policy: 'permanent', active: true, createdAt, updatedAt: createdAt }]);
        if (backendConnectedRef.current) void api.apiCreateResourceShare({ resourceAddress, granteeAddress }).then((srv) => { if (srv?.id) setResourceShares((p) => p.map((s) => (s.id === tempId ? srv : s))); }).catch(() => {});
      },
      setResourceSharePolicy(resourceAddress, granteeAddress, policy) {
        const v = latestRef.current.viewer, updatedAt = nowTime(), expiresAt = computeExpiryIso(policy), active = policy !== 'always_ask';
        const matchShare = (s: ResourceShare, g: string, r: string, t: string) => sameIdentity(s.resourceAddress, r) && sameIdentity(s.grantorAddress, g) && sameIdentity(s.granteeAddress, t);
        setResourceShares((p) => {
          const idx = p.findIndex((s) => matchShare(s, v, resourceAddress, granteeAddress));
          return idx === -1 ? [...p, { id: `share-${shortHex(6)}`, resourceAddress, grantorAddress: v, granteeAddress, policy, expiresAt, active, createdAt: updatedAt, updatedAt }] : p.map((s, i) => (i === idx ? { ...s, policy, expiresAt, active, updatedAt } : s));
        });
        if (backendConnectedRef.current) {
          void api.apiSetResourceSharePolicy({ resourceAddress, granteeAddress, policy }).then((srv) => {
            if (!srv?.id) return;
            setResourceShares((p) => { const idx = p.findIndex((s) => matchShare(s, srv.grantorAddress, srv.resourceAddress, srv.granteeAddress)); return idx === -1 ? [...p, srv] : p.map((s, i) => (i === idx ? srv : s)); });
          }).catch(() => {});
        }
      },
      revokeResourceShare(shareId) {
        setResourceShares((prev) => prev.filter((s) => s.id !== shareId));
        if (backendConnectedRef.current) void api.apiDeleteResourceShare(shareId).catch(() => {});
      },
      async completeOnboarding(localName, displayName) {
        try {
          await api.mapHumanUser({ local_name: localName.trim(), display_name: displayName.trim() || localName.trim() });
          setAuthState({ kind: 'ok' });
          setSessionEpoch((n) => n + 1);
          return null;
        } catch (err) { return errMessage(err); }
      },
      subscribeWorkerLoginUpdates(listener) {
        loginUpdateListenersRef.current.add(listener);
        return () => { loginUpdateListenersRef.current.delete(listener); };
      },
      async updateWorkerAccountSlot(slotId, patch) {
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const slot = await api.updateWorkerAccountSlot(slotId, patch); setWorkerAccounts((p) => upsertById(p, slot, true)); return { slot }; });
      },
      async logoutWorkerAccountSlot(slotId) {
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const slot = await api.logoutWorkerAccountSlot(slotId); setWorkerAccounts((p) => p.map((s) => (s.id === slot.id ? slot : s))); return { slot }; });
      },
      async probeWorkerAccountSlot(slotId) {
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const res = await api.probeWorkerAccountSlot(slotId); return { ok: res.ok }; });
      },
      requestBorrowWorkerAccountSlot: (slotId, reason) => !backendConnectedRef.current ? Promise.resolve({ error: 'Not connected to server' }) : runCatch(async () => ({ result: await api.requestBorrowWorkerAccountSlot(slotId, reason) })),
      startWorkerLoginSession: (input) => runCatch(async () => { const session = await api.startWorkerLoginSession(input); commitLoginSlot(session); return { session }; }),
      getWorkerLoginSession: (loginId) => runCatch(async () => { const session = await api.getWorkerLoginSession(loginId); commitLoginSlot(session); return { session }; }),
      submitWorkerLoginSession: (loginId, input) => runCatch(async () => { const session = await api.submitWorkerLoginSession(loginId, input); commitLoginSlot(session); return { session }; }),
      cancelWorkerLoginSession: (loginId) => runCatch(async () => ({ session: await api.cancelWorkerLoginSession(loginId) })),
      async createTeam(input) {
        const cleanName = input.name.trim();
        if (!cleanName) return { error: 'Team name is required' };
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const team = await api.createStudioTeam({ name: cleanName, description: input.description?.trim() ?? '', memberAddresses: input.memberAddresses }); setTeams((p) => upsertById(p, team, true)); return { team }; });
      },
      async updateTeam(teamId, patch) {
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const team = await api.updateStudioTeam(teamId, patch); setTeams((p) => p.map((t) => (t.id === team.id ? team : t))); return { team }; });
      },
      async deleteTeam(teamId) {
        const dropTeam = () => { setTeams((p) => p.filter((t) => t.id !== teamId)); setWorkerAccounts((p) => p.map((s) => (s.teamIds.includes(teamId) ? { ...s, teamIds: s.teamIds.filter((id) => id !== teamId) } : s))); };
        if (!backendConnectedRef.current) return { deleted: false, error: 'Not connected to server' };
        return runCatch(async () => { const res = await api.deleteStudioTeam(teamId); dropTeam(); return { deleted: Boolean(res?.deleted ?? true) }; });
      },
      async addTeamMember(teamId, address, role) {
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const team = await api.addStudioTeamMember(teamId, address, role); setTeams((p) => p.map((t) => (t.id === team.id ? team : t))); return { team }; });
      },
      async removeTeamMember(teamId, address) {
        if (!backendConnectedRef.current) return { error: 'Not connected to server' };
        return runCatch(async () => { const team = await api.removeStudioTeamMember(teamId, address); setTeams((p) => p.map((t) => (t.id === team.id ? team : t))); return { team }; });
      },
    };
    return apiObj;
  }, [frameRequests, loadThreadWorkspace, refreshBootstrapFromBackend]);

  // Recover traces already streaming locally on reconnect
  useEffect(() => {
    if (!backendConnected || streamReconnecting) return;
    for (const thread of threads) {
      for (const run of thread.items) {
        if (run.type === 'run' && run.rawFrames?.length && needsRunFrames(run)) actions.hydrateRunFrames(thread.id, run.runId);
      }
    }
  }, [actions, backendConnected, streamReconnecting, threads]);

  const isOfflineBlocked = typeof window !== 'undefined' && !usingInitialBootstrapRef.current && bootstrapSettled && authState.kind === 'ok' && (!backendConnected || streamReconnecting);

  const value: StudioContextValue = {
    ...actions,
    bootstrapSettled, backendConnected, streamReconnecting, isOfflineBlocked, peeringEnabled, authState,
    isSiteAdmin, resourceShares, approvalHistory, workerResources, workerAccounts, teams,
    cronjobs, cronjobModalState, secrets, theme, viewer, sites, identities, projects, threads,
    centerView, settingsSection, activeProjectId, activeThreadId, scrollTargetSeq, threadFocusSeq,
    sidebarSearch, timelineFilter, rightPanelOpen, rightPanelMode, fileBrowserOpen,
    selectedRunIdByThread, openTabsByThread, previewTabByThread, activeFileByThread,
    filesByThread, foldersByThread, gitByThread, compareFileByThread, languageOverridesByThread,
    markdownPreviewByThread, revealFileRequest, editorWordWrap, compareSideBySide,
    composerDraftByThread, composerAttachmentsByThread, replyTargetByThread, composerQuotesByThread,
    composerQuoteModeByThread, skippedWakeByThread,
    wikiByProject, activeWikiSlugByProject, wikiDraftMode,
    wikiDraftGroup, wikiDraftTitle, wikiDraftBody, userPinnedByViewer, userArchivedByViewer,
    archivedThreadsOpen, collapsedProjectsByViewer, userThreadDraftsByViewer, mailHolds,
    mailGatePolicy, identityPopover, directoryOpen, newThreadModalOpen, newThreadDefaultProjectId,
    spawnAgentModalOpen, spawnAgentOriginThreadId, lastAgentRename, newProjectModalOpen,
    getIdentity, getProject, getThreadAccess, canViewProject, canManageProject, canDeleteProject,
    canMoveThreadToProject, canPinThread, isThreadUserPinned, isThreadUserArchived,
    getVisibleProjects, getVisibleThreads, getPendingMailHoldsForThread, getVisiblePendingMailHolds,
    getUnreadCountForThread, getUnhandledMentionsForViewer, getSubscribedUpdatesForViewer,
    getDashboardActionableCount, computeThreadWakePlan, getThreadWorkspaceSlug,
  };

  // Initialize selectorStoreRef (already declared above for zero-re-render draft/search updates)
  if (!selectorStoreRef.current) {
    const listeners = new Set<() => void>();
    const channels = { draft: new Set<() => void>(), search: new Set<() => void>() };
    const store: StudioSelectorStore & {
      snapshot: StudioContextValue;
      listeners: Set<() => void>;
      channels: { draft: Set<() => void>; search: Set<() => void> };
    } = {
      snapshot: value,
      listeners,
      channels,
      actions,
      getSnapshot: () => store.snapshot,
      subscribe: (listener) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
      subscribeChannel: (ch, listener) => {
        const set = channels[ch];
        set.add(listener);
        return () => { set.delete(listener); };
      },
    };
    selectorStoreRef.current = store;
  }
  selectorStoreRef.current.snapshot = value;

  useIsomorphicLayoutEffect(() => {
    const store = selectorStoreRef.current;
    if (!store) return;
    for (const listener of store.listeners) listener();
    for (const listener of store.channels.draft) listener();
    for (const listener of store.channels.search) listener();
  });

  return (
    <StudioStoreContext.Provider value={selectorStoreRef.current}>
      <StudioContext.Provider value={value}>{children}</StudioContext.Provider>
    </StudioStoreContext.Provider>
  );
}
