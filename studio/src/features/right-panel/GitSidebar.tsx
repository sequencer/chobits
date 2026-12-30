import { memo, useEffect, useId, useMemo, useState } from 'react';
import { createPortal } from 'react-dom';
import {
  Button,
  Checkbox,
  InlineLoading,
  InlineNotification,
  Layer,
  Modal,
  TextInput,
  Tile,
  Toggle,
} from '@carbon/react';
import {
  Add,
  Branch,
  Checkmark,
  Close,
  Code,
  Copy,
  Download,
  Edit,
  RecentlyViewed,
  Renew,
  TrashCan,
  WarningAlt,
} from '@carbon/icons-react';
import { testGitRepository } from '../../api/httpClient';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { DropdownField } from '../../components/DropdownField';
import { FastIconButton as IconButton, FastTag as Tag } from '../../components/FastCarbon';
import { LETTERS, markWords } from '../../files/git';
import { fileIconName, iconUrl } from '../../files/icons';
import { basename, join, parent } from '../../files/paths';
import { deriveWorkspaceGitRepos } from '../../files/workspaceGit';
import { useI18n, useSliceT } from '../../i18n';
import { REPOSITORY_MESSAGES } from '../../i18n/repositoryMessages';
import { formatVisibleAddress } from '../../lib/identityPrettifier';
import type {
  GitCloneHistoryEntry,
  Thread,
  ThreadManagedRepository,
  ThreadRepositoryAccessMode,
  ThreadRepositoryAuth,
  ThreadRepositoryInput,
  ThreadRepositoryPatch,
  UserSecret,
  WorkspaceFile,
} from '../../types/models';
import { GitBranchPopover } from '../editor/GitBranchPopover';
import { LineCounts } from '../editor/LineCounts';
import '../../styles/carbon-form-controls.scss';
import '../../styles/carbon-inline-loading.scss';
import '../../styles/carbon-modal.scss';
import '../editor/editor.scss';
import './workbench.scss';

const EMPTY_FILES: WorkspaceFile[] = [];
const EMPTY_REPOS: ThreadManagedRepository[] = [];

interface RepoFormDraft {
  repoUrl: string;
  dir: string;
  baseRef: string;
  shallow: boolean;
  auth: ThreadRepositoryAuth;
  username: string;
  secretId: string | null;
  accessMode: ThreadRepositoryAccessMode;
  allowForcePush: boolean;
  autoClone: boolean;
}

const EMPTY_DRAFT: RepoFormDraft = {
  repoUrl: '',
  dir: '',
  baseRef: '',
  shallow: true,
  auth: 'none',
  username: '',
  secretId: null,
  accessMode: 'readOnly',
  allowForcePush: false,
  autoClone: true,
};

function draftFromHistory(entry: GitCloneHistoryEntry, secrets: readonly UserSecret[]): RepoFormDraft {
  const validSecret = entry.secretId && secrets.some((s) => s.id === entry.secretId) ? entry.secretId : null;
  const auth: ThreadRepositoryAuth = entry.secretMissing || (entry.auth !== 'none' && !validSecret) ? 'none' : entry.auth;
  const accessMode: ThreadRepositoryAccessMode = auth === 'none' ? 'readOnly' : entry.accessMode;
  return {
    repoUrl: entry.repoUrl,
    dir: entry.dir,
    baseRef: entry.baseRef,
    shallow: entry.shallow,
    auth,
    username: auth === 'token' || auth === 'password' ? entry.username : '',
    secretId: auth === 'none' ? null : validSecret,
    accessMode,
    allowForcePush: accessMode === 'push' && entry.allowForcePush,
    autoClone: true,
  };
}

function draftFromRepo(repo: ThreadManagedRepository, secrets: readonly UserSecret[]): RepoFormDraft {
  const isOwner = repo.isCredentialOwner;
  const rawSecretId = isOwner ? (repo.secretId ?? null) : null;
  const validSecretId = rawSecretId && secrets.some((s) => s.id === rawSecretId) ? rawSecretId : null;
  return {
    repoUrl: repo.repoUrl,
    dir: repo.dir,
    baseRef: repo.baseRef,
    shallow: repo.shallow,
    auth: repo.auth,
    username: isOwner ? (repo.username ?? '') : '',
    secretId: validSecretId,
    accessMode: repo.accessMode,
    allowForcePush: repo.allowForcePush,
    autoClone: repo.autoClone,
  };
}

function authOptions(url: string, t: (k: keyof (typeof REPOSITORY_MESSAGES)['en']) => string): [ThreadRepositoryAuth, string][] {
  const trimmed = url.trim();
  const isHttps = !trimmed || trimmed.startsWith('https://');
  return isHttps
    ? [['none', t('none')], ['token', t('token')], ['password', t('password')]]
    : [['sshKey', t('sshKey')]];
}

const CLONE_STATUS_LABELS = {
  registered: 'statusRegistered',
  cloning: 'statusCloning',
  cloned: 'statusCloned',
  failed: 'statusFailed',
} as const;

function RemoteUrl({ url }: { url: string }) {
  const t = useSliceT(REPOSITORY_MESSAGES);
  const [feedback, setFeedback] = useState<'copied' | 'copyFailed' | null>(null);

  useEffect(() => {
    if (!feedback) return;
    const timer = window.setTimeout(() => setFeedback(null), 2000);
    return () => window.clearTimeout(timer);
  }, [feedback]);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(url);
      setFeedback('copied');
    } catch {
      setFeedback('copyFailed');
    }
  };

  return (
    <button type="button" className="cb-git-url" title={url} aria-label={t('copyUrl')} onClick={copy}>
      <span role="status">{feedback ? t(feedback) : url}</span>
      {feedback === 'copied' ? <Checkmark size={16} /> : <Copy size={16} />}
    </button>
  );
}

interface RepoEditorFormProps {
  mode: 'add' | 'edit';
  initialDraft: RepoFormDraft;
  editingRepo?: ThreadManagedRepository;
  secrets: readonly UserSecret[];
  busy: boolean;
  onCancel: () => void;
  onSubmit: (draft: RepoFormDraft) => Promise<string | null>;
}

function RepoEditorForm({ mode, initialDraft, editingRepo, secrets, busy, onCancel, onSubmit }: RepoEditorFormProps) {
  const t = useSliceT(REPOSITORY_MESSAGES);
  const idPrefix = useId();
  const [draft, setDraft] = useState<RepoFormDraft>(initialDraft);
  const [branches, setBranches] = useState<string[]>([]);
  const [testing, setTesting] = useState(false);
  const [notice, setNotice] = useState<{ kind: 'success' | 'error'; text: string } | null>(null);

  const patchDraft = (patch: Partial<RepoFormDraft>) => {
    setNotice(null);
    setDraft((prev) => {
      const next = { ...prev, ...patch };
      if (next.auth === 'none') {
        next.username = '';
        next.secretId = null;
        next.accessMode = 'readOnly';
        next.allowForcePush = false;
      } else if (next.auth === 'sshKey') {
        next.username = '';
      }
      if (next.accessMode !== 'push') {
        next.allowForcePush = false;
      }
      return next;
    });
  };

  const handleUrlChange = (repoUrl: string) => {
    setBranches([]);
    const trimmed = repoUrl.trim();
    const isSsh = Boolean(trimmed && !trimmed.startsWith('https://'));
    const nextAuth: ThreadRepositoryAuth = isSsh ? 'sshKey' : (draft.auth === 'sshKey' ? 'none' : draft.auth);
    patchDraft({ repoUrl, auth: nextAuth });
  };

  const needsSecret = draft.auth !== 'none';
  const needsUsername = draft.auth === 'token' || draft.auth === 'password';
  const foreignCredentialLocked = Boolean(
    mode === 'edit' && editingRepo && !editingRepo.isCredentialOwner && editingRepo.hasCredential,
  );
  const selectedSecretId = draft.secretId && secrets.some((s) => s.id === draft.secretId) ? draft.secretId : null;
  const canTest = Boolean(
    draft.repoUrl.trim() &&
    (!needsSecret || selectedSecretId) &&
    (!needsUsername || draft.username.trim()),
  );
  const canSave = foreignCredentialLocked
    ? Boolean(draft.repoUrl.trim()) && (!needsSecret || Boolean(selectedSecretId) || (draft.repoUrl.trim() === editingRepo?.repoUrl && draft.auth === editingRepo?.auth && draft.accessMode === editingRepo?.accessMode && draft.allowForcePush === editingRepo?.allowForcePush))
    : canTest;

  const handleTest = async () => {
    if (!canTest || testing || busy) return;
    setTesting(true);
    setNotice(null);
    try {
      const res = await testGitRepository({
        repoUrl: draft.repoUrl.trim(),
        ...(draft.baseRef.trim() ? { baseRef: draft.baseRef.trim() } : {}),
        auth: draft.auth,
        ...(needsUsername ? { username: draft.username.trim() } : {}),
        ...(needsSecret ? { secretId: draft.secretId } : {}),
      });
      setBranches(res.branches ?? []);
      setDraft((prev) => ({
        ...prev,
        baseRef: prev.baseRef.trim() || res.baseRef || '',
        dir: mode === 'add' && !prev.dir.trim() && res.dir ? res.dir : prev.dir,
      }));
      setNotice({ kind: 'success', text: t('tested') });
    } catch (err) {
      setNotice({ kind: 'error', text: err instanceof Error ? err.message : String(err) });
    } finally {
      setTesting(false);
    }
  };

  const handleSave = async () => {
    setNotice(null);
    const err = await onSubmit(draft);
    if (err) setNotice({ kind: 'error', text: err });
  };

  const authOpts = authOptions(draft.repoUrl, t);
  const secretOpts: [string, string][] = [['', t('selectSecret')], ...secrets.map((s): [string, string] => [s.id, s.name])];
  const branchOpts: [string, string][] = [['', t('remote')], ...branches.map((b): [string, string] => [b, b])];
  const disabled = busy || testing;

  return (
    <Layer withBackground>
      <div className="cb-wb-stack cb-git-form" data-testid={`git-repo-form-${mode}`}>
        {foreignCredentialLocked && editingRepo && (
          <InlineNotification
            kind="info"
            lowContrast
            hideCloseButton
            title={t('foreignCredentialHint', { owner: formatVisibleAddress(editingRepo.ownerAddress) })}
          />
        )}
        <TextInput
          id={`${idPrefix}-url`}
          size="sm"
          labelText={t('url')}
          helperText={t('urlHint')}
          value={draft.repoUrl}
          disabled={disabled}
          onChange={(e) => handleUrlChange(e.target.value)}
        />
        {mode === 'add' && (
          <TextInput
            id={`${idPrefix}-dir`}
            size="sm"
            labelText={t('dirLabel')}
            placeholder={t('dirPlaceholder')}
            value={draft.dir}
            disabled={disabled}
            onChange={(e) => patchDraft({ dir: e.target.value })}
          />
        )}
        <DropdownField
          id={`${idPrefix}-auth`}
          size="sm"
          label={t('auth')}
          value={authOpts.some(([k]) => k === draft.auth) ? draft.auth : authOpts[0]![0]}
          disabled={disabled}
          options={authOpts}
          onChange={(auth) => patchDraft({ auth })}
        />
        {needsUsername && (
          <TextInput
            id={`${idPrefix}-user`}
            size="sm"
            labelText={t('username')}
            value={draft.username}
            disabled={disabled}
            onChange={(e) => patchDraft({ username: e.target.value })}
          />
        )}
        {needsSecret && (
          <DropdownField
            id={`${idPrefix}-secret`}
            size="sm"
            label={t('secret')}
            helperText={draft.auth === 'sshKey' ? t('sshHint') : t('secretHint')}
            value={selectedSecretId ?? ''}
            disabled={disabled}
            options={secretOpts}
            onChange={(val) => patchDraft({ secretId: val || null })}
          />
        )}
        {branches.length > 0 ? (
          <DropdownField
            id={`${idPrefix}-branch-select`}
            size="sm"
            label={t('branch')}
            value={branches.includes(draft.baseRef) ? draft.baseRef : ''}
            disabled={disabled}
            options={branchOpts}
            onChange={(baseRef) => patchDraft({ baseRef })}
          />
        ) : (
          <TextInput
            id={`${idPrefix}-branch`}
            size="sm"
            labelText={t('branch')}
            placeholder={t('branchPlaceholder')}
            value={draft.baseRef}
            disabled={disabled}
            onChange={(e) => patchDraft({ baseRef: e.target.value })}
          />
        )}
        <DropdownField
          id={`${idPrefix}-depth`}
          size="sm"
          label={t('depth')}
          value={draft.shallow ? 'shallow' : 'full'}
          disabled={disabled}
          options={[['shallow', t('shallow')], ['full', t('full')]]}
          onChange={(v) => patchDraft({ shallow: v === 'shallow' })}
        />
        {draft.auth !== 'none' && (
          <>
            <DropdownField
              id={`${idPrefix}-access`}
              size="sm"
              label={t('accessMode')}
              value={draft.accessMode}
              disabled={disabled}
              options={[['readOnly', t('accessReadOnly')], ['push', t('accessPush')]]}
              onChange={(accessMode) => patchDraft({ accessMode })}
            />
            {draft.accessMode === 'push' && (
              <Checkbox
                id={`${idPrefix}-force`}
                labelText={t('allowForcePush')}
                checked={draft.allowForcePush}
                disabled={disabled}
                onChange={(_e, { checked }) => patchDraft({ allowForcePush: checked })}
              />
            )}
          </>
        )}
        <Toggle
          id={`${idPrefix}-autoclone`}
          size="sm"
          labelText={t('autoCloneLabel')}
          labelA={t('onDemandTag')}
          labelB={t('cloneNow')}
          toggled={draft.autoClone}
          disabled={disabled}
          onToggle={(autoClone) => patchDraft({ autoClone })}
        />
        {notice && (
          <InlineNotification
            kind={notice.kind}
            lowContrast
            title={notice.text}
            onCloseButtonClick={() => setNotice(null)}
          />
        )}
        {busy && (
          <InlineLoading
            status="active"
            className="cb-git-inline-loading"
            data-testid="git-repo-form-spinner"
            description={mode === 'add' && draft.autoClone ? t('cloningRepository') : t('savingRepo')}
          />
        )}
        <div className="cb-wb-row-wrap">
          <Button kind="tertiary" size="sm" disabled={!canTest || disabled} onClick={() => void handleTest()}>
            {testing ? t('checking') : t('test')}
          </Button>
          <span className="cb-wb-form-grow" />
          <Button kind="ghost" size="sm" disabled={disabled} onClick={onCancel}>{t('cancel')}</Button>
          <Button
            kind="primary"
            size="sm"
            renderIcon={busy ? undefined : Checkmark}
            disabled={!canSave || disabled}
            onClick={() => void handleSave()}
          >
            {mode === 'add' && busy && draft.autoClone ? t('cloning') : t('save')}
          </Button>
        </div>
      </div>
    </Layer>
  );
}

export interface GitSidebarProps {
  thread: Thread;
}

/** Standalone Git panel: Managed Thread Repository Registry + Per-Repository Working Tree Changes. */
export const GitSidebar = memo(function GitSidebar({ thread }: GitSidebarProps) {
  const { locale, tc } = useI18n();
  const t = useSliceT(REPOSITORY_MESSAGES);
  const actions = useStudioActions();
  const s = useStudioSelector(
    (st) => ({
      theme: st.theme,
      files: st.filesByThread[thread.id] ?? EMPTY_FILES,
      gitRepo: st.gitByThread[thread.id],
      managedRepos: st.threadRepositoriesByThread[thread.id] ?? EMPTY_REPOS,
      history: st.gitCloneHistory,
      secrets: st.secrets,
      activeFile: st.activeFileByThread[thread.id] ?? null,
      canTalk: thread.status === 'open' && st.getThreadAccess(thread).canTalk,
      slug: st.getThreadWorkspaceSlug(thread),
      aigisDisabled: st.aigisOrigin === null || st.serviceReadiness?.aigis === 'disabled',
    }),
    shallowEqual,
  );

  const [addingDraft, setAddingDraft] = useState<RepoFormDraft | null>(null);
  const [presetVersion, setPresetVersion] = useState(0);
  const [editingDir, setEditingDir] = useState<string | null>(null);
  const [confirmRemoveDir, setConfirmRemoveDir] = useState<string | null>(null);
  const [busyAction, setBusyAction] = useState<{ dir: string; kind: 'clone' | 'fetch' | 'remove' } | null>(null);
  const [formBusy, setFormBusy] = useState(false);
  const [panelError, setPanelError] = useState<string | null>(null);

  useEffect(() => {
    void actions.loadThreadRepositories(thread.id);
    void actions.loadThreadWorkspace(thread.id);
  }, [actions, thread.id]);

  const dark = s.theme === 'dark';
  const repoRoot = `/workspaces/${s.slug}`;
  const fileByPath = useMemo(() => new Map(s.files.map((f) => [f.path, f])), [s.files]);
  const gitModel = useMemo(() => deriveWorkspaceGitRepos(repoRoot, s.files, s.gitRepo), [repoRoot, s.files, s.gitRepo]);
  const gitRepoByRoot = useMemo(() => new Map(gitModel.repos.map((r) => [r.root.toLowerCase(), r])), [gitModel.repos]);
  const managedDirSet = useMemo(() => new Set(s.managedRepos.map((r) => r.dir.toLowerCase())), [s.managedRepos]);

  const repoGroupsWithChanges = useMemo(
    () =>
      gitModel.repos.map((r) => ({
        repo: r,
        changes: r.status.changes.filter((c) => c.kind !== 'ignored'),
        managed: r.root ? managedDirSet.has(r.root.toLowerCase()) : false,
      })),
    [gitModel.repos, managedDirSet],
  );
  const totalChanges = useMemo(
    () => repoGroupsWithChanges.reduce((acc, g) => acc + g.changes.length, 0),
    [repoGroupsWithChanges],
  );

  const handleAddSubmit = async (draft: RepoFormDraft): Promise<string | null> => {
    setFormBusy(true);
    setPanelError(null);
    const input: ThreadRepositoryInput = {
      repoUrl: draft.repoUrl.trim(),
      ...(draft.dir.trim() ? { dir: draft.dir.trim() } : {}),
      ...(draft.baseRef.trim() ? { baseRef: draft.baseRef.trim() } : {}),
      shallow: draft.shallow,
      auth: draft.auth,
      ...(draft.auth === 'token' || draft.auth === 'password' ? { username: draft.username.trim() } : {}),
      ...(draft.auth !== 'none' ? { secretId: draft.secretId } : {}),
      accessMode: draft.auth === 'none' ? 'readOnly' : draft.accessMode,
      allowForcePush: draft.auth !== 'none' && draft.accessMode === 'push' && draft.allowForcePush,
      autoClone: draft.autoClone,
    };
    const res = await actions.addThreadRepository(thread.id, input);
    setFormBusy(false);
    if (res.error) return res.error;
    setAddingDraft(null);
    return null;
  };

  const handleEditSubmit = async (repo: ThreadManagedRepository, draft: RepoFormDraft): Promise<string | null> => {
    setFormBusy(true);
    setPanelError(null);
    const patch: ThreadRepositoryPatch = {
      baseRef: draft.baseRef.trim(),
      shallow: draft.shallow,
      autoClone: draft.autoClone,
    };
    const urlChanged = draft.repoUrl.trim() !== repo.repoUrl;
    const authChanged = draft.auth !== repo.auth;
    const accessChanged = draft.accessMode !== repo.accessMode;
    const forceChanged = draft.allowForcePush !== repo.allowForcePush;
    const secretChanged = repo.isCredentialOwner
      ? (draft.secretId ?? null) !== (repo.secretId ?? null) || draft.username.trim() !== (repo.username ?? '')
      : Boolean(draft.secretId || draft.username.trim());

    if (urlChanged) patch.repoUrl = draft.repoUrl.trim();
    if (authChanged || secretChanged) {
      patch.auth = draft.auth;
      patch.username = draft.auth === 'token' || draft.auth === 'password' ? draft.username.trim() : '';
      patch.secretId = draft.auth === 'none' ? null : draft.secretId;
    }
    if (accessChanged || authChanged) {
      patch.accessMode = draft.auth === 'none' ? 'readOnly' : draft.accessMode;
    }
    if (forceChanged || accessChanged || authChanged) {
      patch.allowForcePush = draft.auth !== 'none' && draft.accessMode === 'push' && draft.allowForcePush;
    }

    const res = await actions.updateThreadRepository(thread.id, repo.dir, patch);
    setFormBusy(false);
    if (res.error) return res.error;
    setEditingDir(null);
    return null;
  };

  const handleClone = async (dir: string) => {
    setBusyAction({ dir, kind: 'clone' });
    setPanelError(null);
    const res = await actions.cloneThreadRepository(thread.id, dir);
    setBusyAction((cur) => (cur?.dir === dir && cur.kind === 'clone' ? null : cur));
    if (res.error) setPanelError(res.error);
  };

  const handleFetch = async (dir: string) => {
    setBusyAction({ dir, kind: 'fetch' });
    setPanelError(null);
    const res = await actions.fetchThreadRepositoryRemote(thread.id, dir);
    setBusyAction((cur) => (cur?.dir === dir && cur.kind === 'fetch' ? null : cur));
    if (res.error) setPanelError(res.error);
  };

  const handleRemove = async (dir: string) => {
    setBusyAction({ dir, kind: 'remove' });
    setPanelError(null);
    const res = await actions.removeThreadRepository(thread.id, dir);
    setBusyAction((cur) => (cur?.dir === dir && cur.kind === 'remove' ? null : cur));
    setConfirmRemoveDir(null);
    if (res.error) setPanelError(res.error);
  };

  const handleQuickAddFromHistory = (entry: GitCloneHistoryEntry) => {
    setEditingDir(null);
    setPresetVersion((version) => version + 1);
    setAddingDraft(draftFromHistory(entry, s.secrets));
  };

  const handleRefresh = () => {
    void actions.loadThreadRepositories(thread.id, true);
    void actions.loadThreadWorkspace(thread.id, true);
  };

  const canMutate = s.canTalk && !s.aigisDisabled;

  return (
    <section className="cb-wb-stack" aria-label={t('title')} data-testid="git-sidebar">
      <Tile className="cb-wb-card">
        <div className="cb-wb-card-head">
          <h2 className="cb-wb-card-title">
            <Branch size={16} aria-hidden="true" />
            <span>{t('managedTitle')}</span>
          </h2>
          <div className="cb-wb-inline-group">
            <IconButton kind="ghost" size="sm" label={t('retry')} onClick={handleRefresh}>
              <Renew size={16} />
            </IconButton>
            {canMutate && (
              <IconButton kind="primary" size="sm" label={t('addRepo')} data-testid="git-add-repo-btn"
                onClick={() => { setEditingDir(null); setConfirmRemoveDir(null); setAddingDraft(EMPTY_DRAFT); }}>
                <Add size={16} />
              </IconButton>
            )}
          </div>
        </div>

        {panelError && (
          <InlineNotification
            kind="error"
            lowContrast
            title={panelError}
            onCloseButtonClick={() => setPanelError(null)}
          />
        )}

        {addingDraft && canMutate && createPortal(
          <Modal
            open passiveModal size="md" modalHeading={t('addRepo')} closeButtonLabel={tc('close')}
            onRequestClose={() => { if (!formBusy) setAddingDraft(null); }}
          >
            <div className="cb-git-add">
              <div className="cb-wb-stack" data-testid="git-clone-history">
                <h3 className="cb-wb-section-label">
                  <RecentlyViewed size={14} aria-hidden="true" /> {t('recentHistory')}
                </h3>
                {!s.history.length && <p className="cb-wb-helper">{t('recentHistoryEmpty')}</p>}
                <ul className="cb-wb-list">
                  {s.history.map((entry) => (
                    <li key={entry.repoUrl} className="cb-wb-row-between">
                      <button
                        type="button"
                        className="cb-wb-member-text cb-git-preset"
                        disabled={formBusy}
                        data-testid={`git-history-use-${entry.dir}`}
                        onClick={() => handleQuickAddFromHistory(entry)}
                      >
                        <span className="cb-wb-mono">{entry.dir}</span>
                        <span className="cb-wb-member-meta" title={entry.repoUrl}>{entry.repoUrl}</span>
                        {entry.baseRef && <span className="cb-wb-member-meta">{entry.baseRef}</span>}
                        {entry.secretMissing && (
                          <span className="cb-wb-helper">
                            <WarningAlt size={12} aria-hidden="true" /> {t('secretMissingWarn')}
                          </span>
                        )}
                      </button>
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('removeHistoryItem')}
                        disabled={formBusy}
                        onClick={() => void actions.deleteGitCloneHistoryEntry(entry.repoUrl)}
                      >
                        <Close size={14} />
                      </IconButton>
                    </li>
                  ))}
                </ul>
              </div>
              <RepoEditorForm
                key={presetVersion}
                mode="add"
                initialDraft={addingDraft}
                secrets={s.secrets}
                busy={formBusy}
                onCancel={() => setAddingDraft(null)}
                onSubmit={handleAddSubmit}
              />
            </div>
          </Modal>,
          document.body,
        )}

        {s.managedRepos.length === 0 ? (
          <p className="cb-wb-helper" data-testid="git-no-repos">{t('noReposRegistered')}</p>
        ) : (
          <ul className="cb-wb-list" data-testid="git-managed-repo-list">
            {s.managedRepos.map((repo) => {
              const liveGit = gitRepoByRoot.get(repo.dir.toLowerCase());
              const isCloning = repo.cloneStatus === 'cloning' || (busyAction?.dir === repo.dir && busyAction.kind === 'clone');
              const isFetching = busyAction?.dir === repo.dir && busyAction.kind === 'fetch';
              const isBusy = busyAction?.dir === repo.dir || isCloning;
              const isEditing = editingDir === repo.dir;
              const isConfirmingRemove = confirmRemoveDir === repo.dir;
              return (
                <li key={repo.dir} className="cb-wb-agent-panel" data-testid={`git-repo-card-${repo.dir}`}>
                  <h3 className="cb-git-name">{repo.dir}</h3>
                  <table className="cb-git-properties" aria-label={repo.dir}>
                    <tbody>
                      <tr>
                        <th scope="row">{t('remoteUrl')}</th>
                        <td><RemoteUrl key={repo.repoUrl} url={repo.repoUrl} /></td>
                      </tr>
                      <tr>
                        <th scope="row">{t('status')}</th>
                        <td>
                          {isCloning ? (
                            <InlineLoading
                              status="active"
                              className="cb-git-inline-loading"
                              data-testid={`git-cloning-spinner-${repo.dir}`}
                              description={t('cloningRepository')}
                            />
                          ) : isFetching ? (
                            <InlineLoading
                              status="active"
                              className="cb-git-inline-loading"
                              data-testid={`git-fetching-spinner-${repo.dir}`}
                              description={t('fetching')}
                            />
                          ) : (
                            <>
                              {t(CLONE_STATUS_LABELS[repo.cloneStatus])}
                              {!repo.autoClone && repo.cloneStatus !== 'cloned' && ` · ${t('onDemandTag')}`}
                            </>
                          )}
                        </td>
                      </tr>
                      {liveGit && (liveGit.status.branch || liveGit.status.commit) && (
                        <tr>
                          <th scope="row">{t('currentBranch')}</th>
                          <td><GitBranchPopover status={liveGit.status} /></td>
                        </tr>
                      )}
                      {(repo.resolvedRef || repo.baseRef) && (
                        <tr>
                          <th scope="row">{t('branch')}</th>
                          <td>{repo.resolvedRef || repo.baseRef}</td>
                        </tr>
                      )}
                      <tr>
                        <th scope="row">{t('access')}</th>
                        <td>
                          {t(repo.accessMode === 'push' ? 'accessPushTag' : 'accessReadOnlyTag')}
                          {repo.allowForcePush && ` · ${t('forcePushTag')}`}
                        </td>
                      </tr>
                      <tr>
                        <th scope="row">{t('credentials')}</th>
                        <td>{repo.hasCredential ? formatVisibleAddress(repo.ownerAddress) : t('none')}</td>
                      </tr>
                    </tbody>
                  </table>

                  {repo.hasCredential && !repo.credentialHealthy && (
                    <InlineNotification kind="warning" lowContrast hideCloseButton title={t('credentialUnhealthy')} />
                  )}

                  {repo.lastError && (
                    <InlineNotification kind="error" lowContrast hideCloseButton title={t('statusFailed')} subtitle={repo.lastError} />
                  )}

                  <div className="cb-wb-row-wrap">
                    {canMutate && repo.cloneStatus !== 'cloned' && (
                      <Button
                        kind="primary"
                        size="sm"
                        renderIcon={isCloning ? undefined : Download}
                        disabled={isBusy}
                        data-testid={`git-clone-btn-${repo.dir}`}
                        onClick={() => void handleClone(repo.dir)}
                      >
                        {isCloning ? t('cloning') : t('cloneNow')}
                      </Button>
                    )}
                    {canMutate && repo.cloneStatus === 'cloned' && (
                      <Button
                        kind="tertiary"
                        size="sm"
                        renderIcon={isFetching ? undefined : Renew}
                        disabled={isBusy}
                        data-testid={`git-fetch-btn-${repo.dir}`}
                        onClick={() => void handleFetch(repo.dir)}
                      >
                        {isFetching ? t('fetching') : t('fetchNow')}
                      </Button>
                    )}
                    {repo.cloneStatus === 'cloned' && (
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('openInEditor')}
                        onClick={() => actions.requestRevealInFiles(thread.id, repo.dir)}
                      >
                        <Code size={16} />
                      </IconButton>
                    )}
                    {canMutate && (
                      <>
                        <IconButton
                          kind="ghost"
                          size="sm"
                          label={t('editRepo')}
                          disabled={isBusy}
                          data-testid={`git-edit-btn-${repo.dir}`}
                          onClick={() => {
                            setAddingDraft(null);
                            setConfirmRemoveDir(null);
                            setEditingDir(isEditing ? null : repo.dir);
                          }}
                        >
                          <Edit size={16} />
                        </IconButton>
                        <IconButton
                          kind="ghost"
                          size="sm"
                          label={t('removeRepo')}
                          disabled={isBusy}
                          data-testid={`git-remove-btn-${repo.dir}`}
                          onClick={() => {
                            setEditingDir(null);
                            setConfirmRemoveDir(isConfirmingRemove ? null : repo.dir);
                          }}
                        >
                          <TrashCan size={16} />
                        </IconButton>
                      </>
                    )}
                  </div>

                  {isConfirmingRemove && canMutate && (
                    <Layer withBackground>
                      <div className="cb-wb-stack">
                        <p className="cb-wb-helper">{t('removeHint')}</p>
                        <div className="cb-wb-actions-end">
                          <Button kind="secondary" size="sm" disabled={isBusy} onClick={() => setConfirmRemoveDir(null)}>{t('cancel')}</Button>
                          <Button kind="danger" size="sm" disabled={isBusy} onClick={() => void handleRemove(repo.dir)}>{t('confirmRemove')}</Button>
                        </div>
                      </div>
                    </Layer>
                  )}

                  {isEditing && canMutate && (
                    <RepoEditorForm
                      mode="edit"
                      initialDraft={draftFromRepo(repo, s.secrets)}
                      editingRepo={repo}
                      secrets={s.secrets}
                      busy={formBusy}
                      onCancel={() => setEditingDir(null)}
                      onSubmit={(draft) => handleEditSubmit(repo, draft)}
                    />
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </Tile>

      <Tile className="cb-wb-card" data-testid="git-changes-card">
        <div className="cb-wb-card-head">
          <h2 className="cb-wb-card-title">
            <span>{t('changesTitle')}</span>
            {totalChanges > 0 && <Tag size="sm" type="cool-gray">{totalChanges}</Tag>}
          </h2>
        </div>

        {totalChanges === 0 ? (
          <p className="cb-wb-helper" data-testid="git-no-changes">{t('noChanges')}</p>
        ) : (
          <div className="cb-wb-stack">
            {repoGroupsWithChanges
              .filter((g) => g.changes.length > 0)
              .map(({ repo, changes, managed }) => (
                <div key={repo.root || '__root__'} className="cb-changes-group" data-testid={`git-changes-group-${repo.root || 'root'}`}>
                  <div className="cb-changes-group-header">
                    <span className="cb-changes-group-name cb-wb-mono">
                      {repo.root || s.slug}
                      {!managed && repo.root && (
                        <> <Tag size="sm" type="warm-gray">{t('unmanagedRepoTag')}</Tag></>
                      )}
                    </span>
                    <GitBranchPopover status={repo.status} />
                  </div>
                  <ul className="cb-changes-list">
                    {changes.map((change) => {
                      const wsPath = repo.root ? join(repo.root, change.path) : change.path;
                      const headText = repo.entry.headFiles[change.from ?? change.path];
                      const fileContent = fileByPath.get(wsPath)?.content;
                      const counts = gitModel.getLineStats(repo, change.path, headText, fileContent);
                      const name = basename(change.path);
                      const dir = parent(wsPath);
                      const markSaid = markWords({ kind: change.kind, own: true }, false, locale);
                      return (
                        <li
                          key={wsPath}
                          className="cb-file-tree-row cb-changes-row"
                          data-git={change.kind}
                          aria-selected={s.activeFile === wsPath}
                          title={`${wsPath} · ${markSaid}`}
                        >
                          <button
                            type="button"
                            className="cb-changes-entry"
                            data-testid={`git-change-item-${wsPath}`}
                            onClick={() => actions.openWorkspaceFile(thread.id, wsPath, { preview: false, compare: headText !== undefined })}
                          >
                            <img className="cb-file-tree-icon" src={iconUrl(fileIconName(name), dark)} alt="" draggable={false} />
                            <span className="cb-file-tree-name">
                              {name}
                              {dir ? <span className="cb-changes-folder">{dir}</span> : null}
                            </span>
                            {(counts.added > 0 || counts.removed > 0) && <LineCounts added={counts.added} removed={counts.removed} />}
                            <span className="cb-file-tree-git" aria-label={markSaid}>{LETTERS[change.kind]}</span>
                          </button>
                        </li>
                      );
                    })}
                  </ul>
                </div>
              ))}
          </div>
        )}
      </Tile>
    </section>
  );
});
