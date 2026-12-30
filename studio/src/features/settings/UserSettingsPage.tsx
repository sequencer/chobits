import { reloadStudio } from '../../lib/reloadStudio';
import { matchesThreadIdentity } from '../../types/models';
import { memo, useCallback, useEffect, useEffectEvent, useRef, useState, type ReactNode } from 'react';
import {
  Button, Checkbox, Column, Grid, InlineNotification, Layer, Modal, PasswordInput, RadioTile,
  StructuredListBody, StructuredListCell, StructuredListHead,
  StructuredListRow, StructuredListWrapper,
  Table, TableBody, TableCell, TableContainer, TableExpandHeader, TableExpandRow,
  TableExpandedRow, TableHead, TableHeader, TableRow, TableToolbar, TableToolbarContent,
  TableToolbarSearch, TextArea, TextInput, Tile, TileGroup, Toggle,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { DropdownField } from '../../components/DropdownField';
import { FastIconButton as IconButton, FastTabs, FastTag as Tag } from '../../components/FastCarbon';
import { Add, Archive, ArrowLeft, Edit, Locked, Moon, RecentlyViewed, Restart, SettingsAdjust, StopOutline, Sun, Translate, TrashCan } from '@carbon/icons-react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import '../../lib/carbonSetup';
import { StudioPageHeader } from '../../components/StudioPageHeader';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { formatVisibleName, prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { countHarnessOverrides, hasCustomInstructions } from '../../lib/agentHarness';
import { formatLocalDateTime } from '../../lib/localTime';
import { PreviewSettings } from '../preview/PreviewSettings';
import { CompletionSettings } from './CompletionSettings';
import { setBrowserNotifications, useBrowserNotificationStatus } from '../shell/BrowserNotifications';
import type { Identity, ResourceShare, ResourceSharePolicy, SecretAccessDetail, SecretAuditEvent, SecretLease, UserSecret } from '../../types/models';
import '../../styles/carbon-data-table.scss';
import '../../styles/carbon-empty-states.scss';
import '../../styles/carbon-form-controls.scss';
import '../../styles/carbon-modal.scss';
import '../../styles/carbon-structured-list.scss';
import '../../styles/carbon-tabs.scss';
import '../../styles/carbon-tooltip.scss';
import '../dashboard/dashboard.scss';

type ShellKey = keyof (typeof SHELL_MESSAGES)['en'];

const SHARE_POLICIES: ResourceSharePolicy[] = ['always_ask', '1d', '1w', '1m', '3m', '1y', 'permanent'];
const SETTINGS_SECTIONS = ['general', 'secrets', 'resources', 'resources-history'] as const;
const SECRET_NAME_RE = /^[A-Za-z_][A-Za-z0-9_]{0,63}$/;

const POLICY_LABEL_KEY: Record<string, ShellKey> = {
  '1d': 'settingsResPolicy1d', '1w': 'settingsResPolicy1w', '1m': 'settingsResPolicy1m',
  '3m': 'settingsResPolicy3m', '1y': 'settingsResPolicy1y', permanent: 'settingsResPolicyPermanent',
  always_ask: 'settingsResPolicyAlwaysAsk',
};

const EVENT_LABEL = {
  imported: 'secretEventImported', created: 'secretEventCreated', drafted: 'secretEventDrafted',
  activated: 'secretEventActivated', sites_changed: 'secretEventSites', read: 'secretEventGranted',
  rotated: 'secretEventRotated', version_changed: 'secretEventKept', revoked: 'secretEventRevoked',
  deleted: 'secretEventDeleted',
} as const satisfies Record<SecretAuditEvent['kind'], ShellKey>;

const LEASE_STATUS_META = {
  pending: { kind: 'pending', key: 'settingsSecretsLeaseStatusPending' },
  active: { kind: 'succeeded', key: 'settingsSecretsLeaseStatusActive' },
  exhausted: { kind: 'incomplete', key: 'settingsSecretsLeaseStatusExhausted' },
  revoked: { kind: 'failed', key: 'settingsSecretsLeaseStatusRevoked' },
  expired: { kind: 'not-started', key: 'settingsSecretsLeaseStatusExpired' },
} as const;

function grantLocation({ homeSite, threadId, postSeq }: Pick<SecretLease, 'homeSite' | 'threadId' | 'postSeq'>) {
  return threadId ? `${homeSite ? `${homeSite}/` : ''}${threadId}${postSeq ? ` #${postSeq}` : ''}` : '—';
}

function sameAddr(a?: string | null, b?: string | null): boolean {
  if (!a || !b) return false;
  const pa = parseIdentityAddress(a);
  const pb = parseIdentityAddress(b);
  if (pa.canonical === pb.canonical) return true;
  if (pa.uuid && pb.uuid) return false;
  return pa.shortAtSite.toLowerCase() === pb.shortAtSite.toLowerCase() && pa.shortAtSite.includes('@');
}

function SectionHeader({ id, title, count, subtitle, action }: { id: string; title: string; count?: number; subtitle?: string; action?: ReactNode }) {
  return (
    <div className="cb-section-header">
      <div>
        <div className="cb-section-title-group">
          <h2 id={id} className="cb-section-title">{title}</h2>
          {count !== undefined && <Tag type="cool-gray" size="sm">{count}</Tag>}
        </div>
        {subtitle && <p className="cb-section-subtitle">{subtitle}</p>}
      </div>
      {action && <div className="cb-section-actions">{action}</div>}
    </div>
  );
}

function BrowserNotificationSettings({ viewer }: { viewer: string }) {
  const t = useSliceT(SHELL_MESSAGES);
  const status = useBrowserNotificationStatus(viewer);
  const [pending, setPending] = useState(false);
  const [notice, setNotice] = useState<'browserDismissed' | 'browserFailed'>();
  const toggle = async (enabled: boolean) => {
    setPending(true);
    setNotice(undefined);
    const result = await setBrowserNotifications(viewer, enabled);
    if (result === 'default') setNotice('browserDismissed');
    if (result === 'failed') setNotice('browserFailed');
    setPending(false);
  };
  const hint = status === 'unsupported' ? 'browserUnsupported'
    : status === 'denied' ? 'browserDenied'
    : status === 'unavailable' ? 'browserFailed' : notice;

  return (
    <Tile className="cb-settings-card">
      <div>
        <h2 className="cb-section-title">{t('browserNotifications')}</h2>
        <p id="browser-notifications-description" className="cb-section-subtitle">{t('browserNotificationsDesc')}</p>
      </div>
      <Toggle
        id="browser-notifications" labelText={t('browserNotificationsToggle')}
        labelA={t('browserOff')} labelB={t('browserOn')} toggled={status === 'on'}
        aria-describedby="browser-notifications-description browser-notifications-hint"
        disabled={pending || (status !== 'on' && status !== 'off')}
        onToggle={(enabled) => void toggle(enabled)}
      />
      <div id="browser-notifications-hint" role="status" className="cb-text-secondary">{hint && t(hint)}</div>
    </Tile>
  );
}

export const UserSettingsPage = memo(function UserSettingsPage() {
  const { locale, localePreference, setLocale, tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const tp = useSliceT(PANEL_MESSAGES);
  const {
    centerView, settingsSection, backendConnected, theme, themePreference, viewer, isSiteAdmin, sites, identities, workerResources,
    resourceShares, approvalHistory, secrets, getIdentity, threads,
  } = useStudioSelector(
    (s) => ({
      centerView: s.centerView, settingsSection: s.settingsSection, backendConnected: s.backendConnected, theme: s.theme, themePreference: s.themePreference, viewer: s.viewer,
      isSiteAdmin: s.isSiteAdmin, sites: s.sites, identities: s.identities, workerResources: s.workerResources,
      resourceShares: s.resourceShares, approvalHistory: s.approvalHistory, secrets: s.secrets,
      getIdentity: s.getIdentity, threads: s.threads,
    }),
    shallowEqual,
  );
  const {
    setTheme, openDashboard, openUserSettings, openThread, openAgentConfigModal,
    archiveAgent, unarchiveAgent, deleteAgent, setResourceSharePolicy, createUserSecret, updateUserSecret, deleteUserSecret,
    fetchUserSecretAccesses, revokeSecretLease, refreshUserSecrets,
  } = useStudioActions();

  const [agentFilter, setAgentFilter] = useState('');
  const [deletingAgent, setDeletingAgent] = useState<Identity | null>(null);
  const [deletingAllArchivedOpen, setDeletingAllArchivedOpen] = useState(false);
  const [agentDeleteSubmitting, setAgentDeleteSubmitting] = useState(false);
  const [agentDeleteError, setAgentDeleteError] = useState<string | null>(null);
  const [agentActionError, setAgentActionError] = useState<string | null>(null);
  const [agentActionBusyByAddr, setAgentActionBusyByAddr] = useState<Record<string, boolean>>({});
  const [sharePolicyError, setSharePolicyError] = useState<string | null>(null);
  const [secretFilter, setSecretFilter] = useState('');
  const [expandedSecretIds, setExpandedSecretIds] = useState<Record<string, boolean>>({});
  const [secretDetailsById, setSecretDetailsById] = useState<Record<string, SecretAccessDetail | undefined>>({});
  const [loadingDetailById, setLoadingDetailById] = useState<Record<string, boolean>>({});
  const [secretAccessErrorById, setSecretAccessErrorById] = useState<Record<string, string | null>>({});
  const [secretBannerError, setSecretBannerError] = useState<string | null>(null);

  const [preserved, setPreserved] = useState<string[]>([]);
  const [secretModalOpen, setSecretModalOpen] = useState(false);
  const [editingSecret, setEditingSecret] = useState<UserSecret | null>(null);
  const [formName, setFormName] = useState('');
  const [formDesc, setFormDesc] = useState('');
  const [multiline, setMultiline] = useState(false);
  const [formValue, setFormValue] = useState('');
  const [formError, setFormError] = useState<string | null>(null);
  const [formSubmitting, setFormSubmitting] = useState(false);
  const [deletingSecret, setDeletingSecret] = useState<UserSecret | null>(null);
  const [deleteSubmitting, setDeleteSubmitting] = useState(false);

  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);
  const requestSeqBySecretRef = useRef<Record<string, number>>({});
  const expandedSecretIdsRef = useRef(expandedSecretIds);
  useEffect(() => {
    expandedSecretIdsRef.current = expandedSecretIds;
  }, [expandedSecretIds]);
  const prevSecretStampsRef = useRef<Map<string, string>>(new Map());
  // Publication, remote settlement and expiry can change counts without a credential update.
  const refreshGrantCounts = useEffectEvent(refreshUserSecrets);
  useEffect(() => {
    if (backendConnected && centerView === 'settings' && settingsSection === 'secrets') refreshGrantCounts();
  }, [backendConnected, centerView, settingsSection, viewer]);

  const loadSecretDetail = useCallback(async (secretId: string) => {
    const seq = (requestSeqBySecretRef.current[secretId] ?? 0) + 1;
    requestSeqBySecretRef.current[secretId] = seq;
    setLoadingDetailById((prev) => ({ ...prev, [secretId]: true }));
    setSecretAccessErrorById((prev) => ({ ...prev, [secretId]: null }));
    const res = await fetchUserSecretAccesses(secretId);
    if (!mountedRef.current || requestSeqBySecretRef.current[secretId] !== seq) return;
    setLoadingDetailById((prev) => ({ ...prev, [secretId]: false }));
    if (res.detail) {
      setSecretDetailsById((prev) => ({ ...prev, [secretId]: res.detail }));
      setSecretAccessErrorById((prev) => ({ ...prev, [secretId]: null }));
    } else if (res.error) {
      setSecretAccessErrorById((prev) => ({ ...prev, [secretId]: res.error ?? null }));
    }
  }, [fetchUserSecretAccesses]);

  useEffect(() => {
    const prevStamps = prevSecretStampsRef.current;
    const nextStamps = new Map<string, string>();
    for (const sec of secrets) {
      const stamp = `${sec.updatedAt}:${sec.totalAccessCount}:${sec.activeLeaseCount}:${sec.totalLeaseCount}`;
      nextStamps.set(sec.id, stamp);
      const prevStamp = prevStamps.get(sec.id);
      if (centerView === 'settings' && prevStamp !== undefined && prevStamp !== stamp && expandedSecretIdsRef.current[sec.id]) {
        void loadSecretDetail(sec.id);
      }
    }
    prevSecretStampsRef.current = nextStamps;
  }, [centerView, secrets, loadSecretDetail]);

  if (centerView !== 'settings') return null;

  const illustrationTheme = theme === 'dark' ? 'dark' : 'light';
  const info = getIdentity(viewer);
  const viewerParsed = parseIdentityAddress(info?.address ?? viewer);
  const siteId = info?.site ?? viewerParsed.site;
  const siteInfo = sites.find((s) => s.id === siteId);
  const policyLabel = (policy?: string) => t(POLICY_LABEL_KEY[policy ?? ''] ?? 'settingsResPolicyAlwaysAsk');

  const openSecretModal = (sec: UserSecret | null) => {
    setPreserved([]);
    if (sec) void loadSecretDetail(sec.id);
    setEditingSecret(sec);
    setFormName(sec?.name ?? '');
    setFormDesc(sec?.description ?? '');
    setFormValue('');
    setMultiline(false);
    setFormError(null);
    setSecretModalOpen(true);
  };

  const rotating = Boolean(editingSecret && formValue.trim());
  const changeValue = (value: string) => {
    if (!value.trim()) setPreserved([]);
    setFormValue(value);
  };
  const keepOptions = editingSecret ? secretDetailsById[editingSecret.id]?.leases.filter(
    (lease) => lease.status === 'active' && lease.grantedAt && lease.threadId,
  ) ?? [] : [];

  const handleSaveSecret = async () => {
    const trimmedName = formName.trim();
    if (!SECRET_NAME_RE.test(trimmedName)) return setFormError(t('settingsSecretsNameHint'));
    if (!editingSecret && !formValue.trim()) return setFormError(t('settingsSecretsValueLabel'));
    if (rotating && preserved.some((id) => !keepOptions.some((lease) => lease.id === id))) {
      setPreserved([]);
      return setFormError(t('settingsSecretsGrantChanged'));
    }
    setFormSubmitting(true);
    setFormError(null);
    const res = editingSecret
      ? await updateUserSecret(editingSecret.id, { name: trimmedName, description: formDesc.trim(), ...(formValue.trim() ? { value: formValue, preserveGrantIds: preserved } : {}) })
      : await createUserSecret({ name: trimmedName, description: formDesc.trim(), value: formValue });
    setFormSubmitting(false);
    if (res.error) return setFormError(res.error);
    setFormValue('');
    setMultiline(false);
    setSecretModalOpen(false);
  };

  const handleConfirmDeleteSecret = async () => {
    if (!deletingSecret) return;
    setDeleteSubmitting(true);
    const targetId = deletingSecret.id;
    const res = await deleteUserSecret(targetId);
    setDeleteSubmitting(false);
    if (res.error) setSecretBannerError(res.error);
    else setExpandedSecretIds((prev) => { const next = { ...prev }; delete next[targetId]; return next; });
    setDeletingSecret(null);
  };

  const toggleExpandSecret = (secretId: string) => {
    const nextOpen = !expandedSecretIds[secretId];
    setExpandedSecretIds((prev) => ({ ...prev, [secretId]: nextOpen }));
    if (nextOpen) void loadSecretDetail(secretId);
  };

  const handleRevokeLease = async (secretId: string, leaseId: string) => {
    const res = await revokeSecretLease(leaseId);
    if (res.error) return setSecretBannerError(res.error);
    await loadSecretDetail(secretId);
  };

  const q = secretFilter.trim().toLowerCase();
  const filteredSecrets = q ? secrets.filter((sec) => sec.name.toLowerCase().includes(q) || sec.description.toLowerCase().includes(q)) : secrets;
  const aq = agentFilter.trim().toLowerCase();
  const myAgents = identities.filter(
    (id) =>
      id.kind === 'agent' &&
      (id.canManage ?? (sameAddr(id.creator, viewer) || (!id.creator && id.site === siteId) || (isSiteAdmin && id.site === siteId))),
  );
  const filteredAgents = aq
    ? myAgents.filter((ag) =>
        `${ag.address} ${ag.name} ${ag.displayName} ${ag.harness ?? ''} ${ag.model ?? ''} ${ag.originThreadTitle ?? ''}`
          .toLowerCase()
          .includes(aq),
      )
    : myAgents;
  const archivedAgents = filteredAgents.filter((ag) => Boolean(ag.archived || ag.status === 'archived'));
  const myShares = resourceShares.filter((s) => sameAddr(s.grantorAddress, viewer));

  const handleAgentArchiveToggle = async (address: string, mode: 'archive' | 'unarchive') => {
    if (agentActionBusyByAddr[address]) return;
    setAgentActionError(null);
    setAgentActionBusyByAddr((prev) => ({ ...prev, [address]: true }));
    const res = mode === 'archive' ? await archiveAgent(address) : await unarchiveAgent(address);
    if (!mountedRef.current) return;
    setAgentActionBusyByAddr((prev) => ({ ...prev, [address]: false }));
    if (res.error) setAgentActionError(res.error);
  };

  const handleSetSharePolicy = async (resourceAddress: string, granteeAddress: string, policy: ResourceSharePolicy) => {
    setSharePolicyError(null);
    const res = await setResourceSharePolicy(resourceAddress, granteeAddress, policy);
    if (!mountedRef.current) return;
    if (res.error) setSharePolicyError(res.error);
  };

  const handleConfirmDeleteAgent = async () => {
    if (!deletingAgent || agentDeleteSubmitting) return;
    setAgentDeleteSubmitting(true);
    setAgentDeleteError(null);
    const res = await deleteAgent(deletingAgent.address);
    setAgentDeleteSubmitting(false);
    if (!res.ok) setAgentDeleteError(res.error ?? tc('errorTitle'));
    else setDeletingAgent(null);
  };

  const handleConfirmDeleteAllArchived = async () => {
    if (agentDeleteSubmitting || archivedAgents.length === 0) return;
    setAgentDeleteSubmitting(true);
    setAgentDeleteError(null);
    for (const ag of archivedAgents) {
      const res = await deleteAgent(ag.address);
      if (!res.ok) {
        setAgentDeleteError(res.error ?? tc('errorTitle'));
        setAgentDeleteSubmitting(false);
        return;
      }
    }
    setAgentDeleteSubmitting(false);
    setDeletingAllArchivedOpen(false);
  };

  const sharesByResource = new Map<string, ResourceShare[]>();
  for (const share of myShares) {
    const cur = sharesByResource.get(share.resourceAddress) ?? [];
    cur.push(share);
    sharesByResource.set(share.resourceAddress, cur);
  }
  const resourceGroups = Array.from(sharesByResource.entries()).sort(([a], [b]) => a.localeCompare(b));
  const sortedApprovals = [...approvalHistory].sort((a, b) => b.createdAt.localeCompare(a.createdAt));
  const selectedTabIndex = Math.max(0, SETTINGS_SECTIONS.indexOf(settingsSection));

  return (
    <div className="gl-dashboard" data-testid="user-settings-page">
      <StudioPageHeader
        breadcrumbs={[{
          key: 'dashboard',
          label: t('topbarDashboard'),
          href: '/',
          onClick: (e) => { e.preventDefault(); openDashboard(); },
        }]}
        breadcrumbAriaLabel={t('topbarNavAria')}
        title={t('settingsTitle')}
        subtitle={<span className="cb-inline-flex"><span>{t('settingsSubtitlePrefix')}</span><IdentityBadge address={viewer} alwaysFull /></span>}
      />

      <div className="cb-settings-tabs-bar">
        <Grid fullWidth>
          <Column sm={4} md={8} lg={16}>
            <FastTabs
              selectedIndex={selectedTabIndex}
              onChange={({ selectedIndex }) => openUserSettings(SETTINGS_SECTIONS[selectedIndex] ?? 'general')}
              ariaLabel={t('settingsTitle')}
              tabs={[
                t('settingsTabGeneral'),
                `${t('settingsTabSecrets')}${secrets.length > 0 ? ` (${secrets.length})` : ''}`,
                `${t('settingsTabResources')}${myShares.length > 0 ? ` (${myShares.length})` : ''}`,
                `${t('settingsTabApprovals')}${sortedApprovals.length > 0 ? ` (${sortedApprovals.length})` : ''}`,
              ]}
            />
          </Column>
        </Grid>
      </div>

      <div className="cds--tab-content cb-settings-tab-panel" role="tabpanel">
        {selectedTabIndex === 0 && (
          <div className="cb-settings-panel-stack">
              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={8} lg={16}>
                  <section aria-labelledby="settings-profile-heading">
                    <SectionHeader id="settings-profile-heading" title={t('settingsProfileSection')} />
                    <Tile className="cb-profile-tile">
                      <Avatar address={viewer} size="xl" />
                      <div className="cb-profile-info">
                        <div className="cb-profile-name-row">
                          <h3 className="cb-profile-name">{info?.displayName ?? formatVisibleName(viewer)}</h3>
                          <IdentityBadge address={viewer} alwaysFull />
                        </div>
                        {viewerParsed.uuid && <div className="cb-mono-meta">~{viewerParsed.uuid}</div>}
                        <div className="cb-text-secondary">
                          {t('settingsRoleLabel')}: {info?.role ?? 'Collaborator'}
                          {siteInfo && <> · {t('settingsHomeSite')}: {siteInfo.label} <span className="cb-mono-meta">({siteInfo.id})</span></>}
                        </div>
                      </div>
                    </Tile>
                  </section>
                </Column>
              </Grid>

              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={4} lg={8}>
                  <Tile className="cb-settings-card">
                    <div>
                      <h2 className="cb-section-title">{t('settingsAppearanceSection')}</h2>
                      <p className="cb-section-subtitle">{t('settingsThemeDesc')}</p>
                    </div>
                    <Layer>
                      <TileGroup name="studio-theme-group" legend={t('settingsAppearanceSection')} valueSelected={themePreference} onChange={(s) => (s === 'auto' || s === 'light' || s === 'dark') && setTheme(s)}>
                        <RadioTile id="theme-option-auto" value="auto" checked={themePreference === 'auto'}>
                          <div className="cb-option-tile-head">{t('settingsThemeAuto')}</div>
                          <span className="cb-option-tile-desc">{t('settingsThemeAutoDesc')}</span>
                        </RadioTile>
                        <RadioTile id="theme-option-light" value="light" checked={themePreference === 'light'}>
                          <div className="cb-option-tile-head"><Sun size={16} aria-hidden="true" /><span>{t('settingsThemeLightTitle')}</span></div>
                          <span className="cb-option-tile-desc">{t('settingsThemeLightDesc')}</span>
                        </RadioTile>
                        <RadioTile id="theme-option-dark" value="dark" checked={themePreference === 'dark'}>
                          <div className="cb-option-tile-head"><Moon size={16} aria-hidden="true" /><span>{t('settingsThemeDarkTitle')}</span></div>
                          <span className="cb-option-tile-desc">{t('settingsThemeDarkDesc')}</span>
                        </RadioTile>
                      </TileGroup>
                    </Layer>
                  </Tile>
                </Column>

                <Column sm={4} md={4} lg={8}>
                  <Tile className="cb-settings-card">
                    <div>
                      <h2 className="cb-section-title">{t('settingsLanguageSection')}</h2>
                      <p className="cb-section-subtitle">{t('settingsLanguageDesc')}</p>
                    </div>
                    <Layer>
                      <TileGroup name="studio-locale-group" legend={t('settingsLanguageSection')} valueSelected={localePreference} onChange={(s) => (s === 'auto' || s === 'zh-CN' || s === 'en') && setLocale(s)}>
                        <RadioTile id="locale-option-auto" value="auto" checked={localePreference === 'auto'}>
                          <div className="cb-option-tile-head">{t('settingsLanguageAuto')}</div>
                          <span className="cb-option-tile-desc">{t('settingsLanguageAutoDesc')}</span>
                        </RadioTile>
                        <RadioTile id="locale-option-zh" value="zh-CN" checked={localePreference === 'zh-CN'}>
                          <div className="cb-option-tile-head"><Translate size={16} aria-hidden="true" /><span>{t('settingsLangZhTitle')}</span></div>
                          <span className="cb-option-tile-desc">{t('settingsLangZhDesc')}</span>
                        </RadioTile>
                        <RadioTile id="locale-option-en" value="en" checked={localePreference === 'en'}>
                          <div className="cb-option-tile-head"><Translate size={16} aria-hidden="true" /><span>{t('settingsLangEnTitle')}</span></div>
                          <span className="cb-option-tile-desc">{t('settingsLangEnDesc')}</span>
                        </RadioTile>
                      </TileGroup>
                    </Layer>
                  </Tile>
                </Column>
              </Grid>

              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={8} lg={16}>
                  <BrowserNotificationSettings key={viewer} viewer={viewer} />
                </Column>
              </Grid>

              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={8} lg={16}>
                  <Tile className="cb-settings-card">
                    <SectionHeader
                      id="settings-reload-heading"
                      title={t('settingsReloadTitle')}
                      subtitle={t('settingsReloadDesc')}
                      action={
                        <Button type="button" kind="tertiary" size="sm" renderIcon={Restart} onClick={reloadStudio}>
                          {t('errorBoundaryReloadBtn')}
                        </Button>
                      }
                    />
                  </Tile>
                </Column>
              </Grid>

              {isSiteAdmin && <PreviewSettings key={viewer} />}
              <CompletionSettings key={viewer} viewer={viewer} admin={isSiteAdmin} />

              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={8} lg={16}>
                  <section aria-labelledby="settings-agents-heading">
                    <SectionHeader
                      id="settings-agents-heading"
                      title={t('settingsSpawnedAgentsHeading')}
                      count={filteredAgents.length}
                      subtitle={t('settingsSpawnedAgentsDesc')}
                      action={
                        archivedAgents.length > 0 ? (
                          <Button kind="danger--tertiary" size="sm" renderIcon={TrashCan} onClick={() => { setAgentDeleteError(null); setDeletingAllArchivedOpen(true); }}>
                            {t('settingsDeleteArchivedBtn', { count: archivedAgents.length })}
                          </Button>
                        ) : undefined
                      }
                    />
                    {agentActionError && (
                      <InlineNotification kind="error" lowContrast title={tc('errorTitle')} subtitle={agentActionError} onCloseButtonClick={() => setAgentActionError(null)} />
                    )}
                    {myAgents.length > 0 && (
                      <div className="cb-site-search-bar">
                        <TextInput
                          id="settings-agents-filter"
                          size="sm"
                          labelText={t('settingsAgentSearchPlaceholder')}
                          hideLabel
                          placeholder={t('settingsAgentSearchPlaceholder')}
                          value={agentFilter}
                          onChange={(e) => setAgentFilter(e.target.value)}
                        />
                      </div>
                    )}
                    {filteredAgents.length > 0 ? (
                      <div className="cb-table-wrap">
                        <StructuredListWrapper isCondensed>
                          <StructuredListHead>
                            <StructuredListRow head>
                              {[tc('kindAgent'), t('spawnAgentModelLabel'), t('sidebarThreads'), tc('statusActive'), t('topbarSettings')].map((h) => (
                                <StructuredListCell key={h} head>{h}</StructuredListCell>
                              ))}
                            </StructuredListRow>
                          </StructuredListHead>
                          <StructuredListBody>
                            {filteredAgents.map((agent) => {
                              const isArchived = Boolean(agent.archived || agent.status === 'archived');
                              return (
                                <StructuredListRow key={agent.address}>
                                  <StructuredListCell>
                                    <span className="cb-inline-flex"><Avatar address={agent.address} size="sm" /><IdentityBadge address={agent.address} alwaysFull /></span>
                                  </StructuredListCell>
                                  <StructuredListCell>
                                    <div className="cb-dir-tag-row">
                                      <span className="cb-mono-meta">{agent.harness ?? 'agent'} · {agent.model ?? '-'}</span>
                                      {countHarnessOverrides(agent.harnessConfig) > 0 && <Tag size="sm" type="blue">{countHarnessOverrides(agent.harnessConfig)} {locale === 'zh-CN' ? '项参数' : 'overrides'}</Tag>}
                                      {hasCustomInstructions(agent.harnessConfig) && <Tag size="sm" type="teal">{locale === 'zh-CN' ? '提示词' : 'Prompt'}</Tag>}
                                    </div>
                                  </StructuredListCell>
                                  <StructuredListCell>
                                    {agent.originThreadId ? (
                                      <Button kind="ghost" size="sm" onClick={() => openThread(agent.originThreadId!)}>
                                        #{agent.originThreadIid ?? '?'}{agent.originThreadTitle ? ` ${agent.originThreadTitle}` : ''}
                                      </Button>
                                    ) : <span className="cb-text-helper">—</span>}
                                  </StructuredListCell>
                                  <StructuredListCell>
                                    <IconIndicator kind={isArchived ? 'failed' : 'succeeded'} label={isArchived ? tp('archivedBadge') : tc('statusActive')} />
                                  </StructuredListCell>
                                  <StructuredListCell>
                                    <span className="cb-inline-flex">
                                      {!isArchived ? (
                                        <>
                                          <Button kind="ghost" size="sm" renderIcon={SettingsAdjust} onClick={() => openAgentConfigModal(agent.address)}>{locale === 'zh-CN' ? '配置' : 'Configure'}</Button>
                                          <Button kind="ghost" size="sm" renderIcon={Archive} disabled={Boolean(agentActionBusyByAddr[agent.address])} onClick={() => void handleAgentArchiveToggle(agent.address, 'archive')}>{tp('archiveAgentBtn')}</Button>
                                        </>
                                      ) : (
                                        <Button kind="ghost" size="sm" renderIcon={Restart} disabled={Boolean(agentActionBusyByAddr[agent.address])} onClick={() => void handleAgentArchiveToggle(agent.address, 'unarchive')}>{t('settingsUnarchiveAgentBtn')}</Button>
                                      )}
                                      <Button kind="danger--ghost" size="sm" renderIcon={TrashCan} onClick={() => { setAgentDeleteError(null); setDeletingAgent(agent); }}>{t('settingsDeleteAgentBtn')}</Button>
                                    </span>
                                  </StructuredListCell>
                                </StructuredListRow>
                              );
                            })}
                          </StructuredListBody>
                        </StructuredListWrapper>
                      </div>
                    ) : (
                      <Tile className="cb-empty-tile">
                        <NoDataEmptyState size="sm" illustrationTheme={illustrationTheme} title={t('settingsSpawnedAgentsHeading')} subtitle={t('settingsNoSpawnedAgents')} />
                      </Tile>
                    )}
                  </section>
                </Column>
              </Grid>
            </div>
        )}

        {selectedTabIndex === 1 && (
            <div className="cb-settings-panel-stack">
              {secretBannerError && (
                <Grid fullWidth className="cb-grid-default">
                  <Column sm={4} md={8} lg={16}>
                    <InlineNotification kind="error" lowContrast title={t('settingsTabSecrets')} subtitle={secretBannerError} onCloseButtonClick={() => setSecretBannerError(null)} />
                  </Column>
                </Grid>
              )}
              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={8} lg={16}>
                  <section aria-labelledby="settings-secrets-heading">
                    {secrets.length === 0 ? (
                      <>
                        <SectionHeader
                          id="settings-secrets-heading"
                          title={t('settingsSecretsHeading')}
                          count={0}
                          subtitle={t('settingsSecretsDesc')}
                          action={<Button kind="primary" size="sm" renderIcon={Add} onClick={() => openSecretModal(null)}>{t('settingsSecretsAddBtn')}</Button>}
                        />
                        <Tile className="cb-empty-tile">
                          <NoDataEmptyState
                            size="sm"
                            illustrationTheme={illustrationTheme}
                            title={t('settingsSecretsEmptyTitle')}
                            subtitle={t('settingsSecretsEmptyDesc')}
                            action={<Button kind="primary" size="sm" renderIcon={Add} onClick={() => openSecretModal(null)}>{t('settingsSecretsAddBtn')}</Button>}
                          />
                        </Tile>
                      </>
                    ) : (
                      <TableContainer title={t('settingsSecretsHeading')} description={t('settingsSecretsDesc')}>
                        <TableToolbar>
                          <TableToolbarContent>
                            <TableToolbarSearch
                              persistent
                              placeholder={t('settingsSecretsSearchPlaceholder')}
                              value={secretFilter}
                              onChange={(e) => setSecretFilter(typeof e === 'string' ? e : e && 'target' in e ? e.target.value : '')}
                            />
                            <Button kind="primary" renderIcon={Add} onClick={() => openSecretModal(null)}>{t('settingsSecretsAddBtn')}</Button>
                          </TableToolbarContent>
                        </TableToolbar>
                        <Table aria-label={t('settingsSecretsHeading')} size="lg">
                          <TableHead>
                            <TableRow>
                              <TableExpandHeader id="secret-expand-header" />
                              {(['settingsSecretsColName', 'settingsSecretsColDesc', 'settingsSecretsColLeases', 'settingsSecretsColAccesses', 'settingsSecretsColLastAccess', 'settingsSecretsColUpdated', 'settingsSecretsColActions'] as const).map((k) => (
                                <TableHeader key={k}>{t(k)}</TableHeader>
                              ))}
                            </TableRow>
                          </TableHead>
                          <TableBody>
                            {filteredSecrets.map((sec) => (
                              <SecretTableRow
                                key={sec.id}
                                sec={sec}
                                isExpanded={Boolean(expandedSecretIds[sec.id])}
                                expandRowId={`secret-expanded-${sec.id}`}
                                detail={secretDetailsById[sec.id]}
                                isLoadingDetail={Boolean(loadingDetailById[sec.id])}
                                loadError={secretAccessErrorById[sec.id] ?? null}
                                onRetryLoad={() => void loadSecretDetail(sec.id)}
                                onToggleExpand={() => toggleExpandSecret(sec.id)}
                                onEdit={() => openSecretModal(sec)}
                                onDelete={() => setDeletingSecret(sec)}
                                onRevokeLease={(leaseId) => void handleRevokeLease(sec.id, leaseId)}
                              />
                            ))}
                          </TableBody>
                        </Table>
                      </TableContainer>
                    )}
                  </section>
                </Column>
              </Grid>
            </div>
        )}

        {selectedTabIndex === 2 && (
            <div className="cb-settings-panel-stack">
              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={8} lg={16}>
                  <section aria-labelledby="settings-resources-heading">
                    <SectionHeader
                      id="settings-resources-heading"
                      title={t('settingsResHeading')}
                      count={myShares.length}
                      subtitle={t('settingsResDesc')}
                      action={
                        <Button kind="tertiary" size="sm" renderIcon={RecentlyViewed} onClick={() => openUserSettings('resources-history')}>
                          {t('settingsOpenHistoryBtn', { count: sortedApprovals.length })}
                        </Button>
                      }
                    />
                    {sharePolicyError && (
                      <InlineNotification kind="error" lowContrast title={tc('errorTitle')} subtitle={sharePolicyError} onCloseButtonClick={() => setSharePolicyError(null)} />
                    )}
                    {resourceGroups.length > 0 ? (
                      <div className="cb-resource-group-list">
                        {resourceGroups.map(([resourceAddr, groupShares]) => {
                          const resIdentity = getIdentity(resourceAddr);
                          const workerMeta = workerResources.find((w) => sameAddr(w.address, resourceAddr));
                          return (
                            <Tile key={resourceAddr} className="cb-resource-group-tile">
                              <div className="cb-resource-group-head">
                                <div className="cb-inline-flex">
                                  {resIdentity ? <IdentityBadge address={resourceAddr} alwaysFull /> : (
                                    <strong className="mono">{workerMeta ? `${workerMeta.name} (${workerMeta.harness}@${workerMeta.site})` : resourceAddr}</strong>
                                  )}
                                  {resIdentity?.harness && (
                                    <span className="cb-mono-meta">{resIdentity.harness}{resIdentity.model ? ` · ${resIdentity.model}` : ''}</span>
                                  )}
                                </div>
                                <Tag type="blue" size="sm">{t('settingsResOwnerNote')}</Tag>
                              </div>
                              <div className="cb-table-wrap cb-settings-res-table">
                              <StructuredListWrapper isCondensed>
                                <StructuredListHead>
                                  <StructuredListRow head>
                                    {[t('settingsResRequesterCol'), tc('statusActive'), t('settingsResPolicyLabel')].map((h) => (
                                      <StructuredListCell key={h} head>{h}</StructuredListCell>
                                    ))}
                                  </StructuredListRow>
                                </StructuredListHead>
                                <StructuredListBody>
                                  {groupShares.map((share) => {
                                    const expMs = share.expiresAt ? Date.parse(share.expiresAt) : NaN;
                                    const expired = !Number.isNaN(expMs) && expMs <= Date.now();
                                    const count = share.requestCount ?? 0;
                                    const reqMeta = share.lastRequestedAt
                                      ? t('settingsResRequestsMeta', { count, time: formatLocalDateTime(share.lastRequestedAt) })
                                      : t('settingsResNeverRequested', { count });
                                    return (
                                      <StructuredListRow key={`${share.resourceAddress}:${share.granteeAddress}`}>
                                        <StructuredListCell>
                                          <div className="cb-profile-info">
                                            <span className="cb-inline-flex"><Avatar address={share.granteeAddress} size="sm" /><IdentityBadge address={share.granteeAddress} alwaysFull /></span>
                                            <span className="cb-text-helper">{reqMeta}</span>
                                          </div>
                                        </StructuredListCell>
                                        <StructuredListCell>
                                          {share.expiresAt ? (
                                            <IconIndicator kind={expired ? 'failed' : 'succeeded'} label={expired ? t('settingsResExpiredBadge') : t('settingsResExpiresAt', { time: formatLocalDateTime(share.expiresAt) })} />
                                          ) : <IconIndicator kind="normal" label={policyLabel(share.policy)} />}
                                        </StructuredListCell>
                                        <StructuredListCell>
                                          <Layer>
                                            <div className="cb-policy-select-wrap">
                                              <DropdownField
                                                id={`share-policy-${encodeURIComponent(`${share.resourceAddress}-${share.granteeAddress}`)}`}
                                                size="sm"
                                                hideLabel
                                                label={`${t('settingsResPolicyLabel')} · ${share.granteeAddress}`}
                                                value={share.policy}
                                                onChange={(value) => void handleSetSharePolicy(share.resourceAddress, share.granteeAddress, value)}
                                                options={SHARE_POLICIES.map((pol) => [pol, policyLabel(pol)])}
                                              />
                                            </div>
                                          </Layer>
                                        </StructuredListCell>
                                      </StructuredListRow>
                                    );
                                  })}
                                </StructuredListBody>
                              </StructuredListWrapper>
                              </div>
                            </Tile>
                          );
                        })}
                      </div>
                    ) : (
                      <Tile className="cb-empty-tile">
                        <NoDataEmptyState size="sm" illustrationTheme={illustrationTheme} title={t('settingsResHeading')} subtitle={t('settingsResEmpty')} />
                      </Tile>
                    )}
                  </section>
                </Column>
              </Grid>
            </div>
        )}

        {selectedTabIndex === 3 && (
            <div className="cb-settings-panel-stack">
              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={8} lg={16}>
                  <section aria-labelledby="settings-approvals-heading">
                    <SectionHeader
                      id="settings-approvals-heading"
                      title={t('settingsApprovalsHeading')}
                      count={sortedApprovals.length}
                      subtitle={t('settingsApprovalsDesc')}
                      action={
                        <Button kind="tertiary" size="sm" renderIcon={ArrowLeft} onClick={() => openUserSettings('resources')}>
                          {t('settingsBackToResourcesBtn').replace(/^←\s*/, '')}
                        </Button>
                      }
                    />
                    {sortedApprovals.length > 0 ? (
                      <div className="cb-table-wrap">
                        <StructuredListWrapper isCondensed>
                          <StructuredListHead>
                            <StructuredListRow head>
                              {[t('settingsTabApprovals'), t('settingsResRequesterCol'), t('sidebarThreads'), t('settingsResPolicyLabel')].map((h) => (
                                <StructuredListCell key={h} head>{h}</StructuredListCell>
                              ))}
                            </StructuredListRow>
                          </StructuredListHead>
                          <StructuredListBody>
                            {sortedApprovals.map((rec) => {
                              const thread = threads.find((item) => matchesThreadIdentity(item, rec));
                              return (
                                <StructuredListRow key={rec.id}>
                                  <StructuredListCell>
                                    <div className="cb-profile-info">
                                      <IconIndicator
                                        kind={rec.decision === 'approved' ? 'succeeded' : 'failed'}
                                        label={rec.decision === 'approved' ? t('settingsApprovalApprovedBadge') : t('settingsApprovalRejectedBadge')}
                                      />
                                      <time className="cb-mono-meta">{formatLocalDateTime(rec.createdAt)}</time>
                                    </div>
                                  </StructuredListCell>
                                  <StructuredListCell>
                                    <div className="cb-profile-info">
                                      <span className="cb-inline-flex">
                                        <IdentityBadge address={rec.requesterAddress} alwaysFull />
                                        <span className="cb-text-helper">{t('inboxGateWantsToAccess')}</span>
                                        <IdentityBadge address={rec.resourceAddress} alwaysFull />
                                      </span>
                                      {rec.reason && <span className="cb-text-helper">{prettifyPlainTextMentions(rec.reason, { mode: 'name-only' })}</span>}
                                    </div>
                                  </StructuredListCell>
                                  <StructuredListCell>
                                    {thread ? (
                                      <Button kind="ghost" size="sm" onClick={() => openThread(thread.id)}>
                                        #{thread.iid} {thread.title}
                                      </Button>
                                    ) : <span className="cb-text-helper">—</span>}
                                  </StructuredListCell>
                                  <StructuredListCell>
                                    {rec.policyApplied ? (
                                      <span className="cb-text-secondary">{t('settingsApprovalPolicyMeta', { policy: policyLabel(rec.policyApplied) })}</span>
                                    ) : <span className="cb-text-helper">—</span>}
                                  </StructuredListCell>
                                </StructuredListRow>
                              );
                            })}
                          </StructuredListBody>
                        </StructuredListWrapper>
                      </div>
                    ) : (
                      <Tile className="cb-empty-tile">
                        <NoDataEmptyState size="sm" illustrationTheme={illustrationTheme} title={t('settingsApprovalsHeading')} subtitle={t('settingsApprovalsEmpty')} />
                      </Tile>
                    )}
                  </section>
                </Column>
              </Grid>
            </div>
        )}
      </div>

      {secretModalOpen && (
        <Modal
          open
          modalHeading={editingSecret ? t('settingsSecretsModalEditTitle') : t('settingsSecretsModalAddTitle')}
          primaryButtonText={rotating
            ? preserved.length ? t('settingsSecretsRotateSelected', { count: preserved.length }) : t('settingsSecretsRotateAll')
            : t('settingsSecretsModalSaveBtn')}
          secondaryButtonText={t('spawnAgentCancelBtn')}
          primaryButtonDisabled={formSubmitting || Boolean(rotating && editingSecret && loadingDetailById[editingSecret.id])}
          onRequestClose={() => { if (!formSubmitting) { setFormValue(''); setSecretModalOpen(false); } }}
          onRequestSubmit={() => void handleSaveSecret()}
        >
          <div className="cb-secret-modal-stack">
            {editingSecret && <p className="cb-text-secondary">{t('settingsSecretsEditHint')}</p>}
            {formError && <InlineNotification kind="error" lowContrast title={t('settingsTabSecrets')} subtitle={formError} onCloseButtonClick={() => setFormError(null)} />}
            <TextInput id="secret-form-name" labelText={t('settingsSecretsNameLabel')} placeholder={t('settingsSecretsNamePlaceholder')} helperText={t('settingsSecretsNameHint')} value={formName} onChange={(e) => setFormName(e.target.value)} data-modal-primary-focus />
            <TextInput id="secret-form-desc" labelText={t('settingsSecretsDescLabel')} placeholder={t('settingsSecretsDescPlaceholder')} value={formDesc} onChange={(e) => setFormDesc(e.target.value)} />
            <Toggle id="secret-input-format" labelText={t('settingsSecretsFormat')}
              labelA={t('settingsSecretsSingle')} labelB={t('settingsSecretsMulti')}
              toggled={multiline} disabled={Boolean(formValue)} onToggle={setMultiline} />
            {multiline ? (
              <TextArea id="secret-form-value-multiline" labelText={editingSecret ? t('settingsSecretsValueEditLabel') : t('settingsSecretsValueLabel')} placeholder={t('settingsSecretsValuePlaceholder')} rows={4} value={formValue} onChange={(e) => changeValue(e.target.value)} />
            ) : (
              <PasswordInput id="secret-form-value" labelText={editingSecret ? t('settingsSecretsValueEditLabel') : t('settingsSecretsValueLabel')} placeholder={t('settingsSecretsValuePlaceholder')} value={formValue} onChange={(e) => changeValue(e.target.value)} />
            )}
            {editingSecret && rotating && (
              <fieldset>
                <legend>{t('settingsSecretsKeep')}</legend>
                <p className="cb-text-secondary">{t('settingsSecretsKeepHint')}</p>
                {loadingDetailById[editingSecret.id] && <p>{t('settingsSecretsAuditLoading')}</p>}
                {secretAccessErrorById[editingSecret.id] && <p role="alert">{secretAccessErrorById[editingSecret.id]}</p>}
                {keepOptions.map((lease) => (
                  <Checkbox key={lease.id} id={`preserve-${lease.id}`}
                    labelText={`${grantLocation(lease)} · $${lease.secretName}@${parseIdentityAddress(editingSecret.ownerAddress).site} · ${lease.usedCount}/${lease.maxUses} · ${formatLocalDateTime(lease.expiresAt)}`}
                    checked={preserved.includes(lease.id)} disabled={formSubmitting}
                    onChange={(_, { checked }) => setPreserved((ids) => checked ? [...ids, lease.id] : ids.filter((id) => id !== lease.id))} />
                ))}
              </fieldset>
            )}
          </div>
        </Modal>
      )}

      {deletingSecret && (
        <Modal
          open
          danger
          size="sm"
          modalHeading={t('settingsSecretsDeleteConfirmTitle')}
          primaryButtonText={t('settingsSecretsDeleteBtn')}
          secondaryButtonText={t('spawnAgentCancelBtn')}
          primaryButtonDisabled={deleteSubmitting}
          onRequestClose={() => !deleteSubmitting && setDeletingSecret(null)}
          onRequestSubmit={() => void handleConfirmDeleteSecret()}
        >
          <p className="cb-text-secondary">{t('settingsSecretsDeleteConfirmBody', { name: deletingSecret.name })}</p>
        </Modal>
      )}

      {deletingAgent && (
        <Modal
          open
          danger
          size="sm"
          modalHeading={t('settingsDeleteAgentConfirmTitle')}
          primaryButtonText={t('settingsDeleteAgentBtn')}
          secondaryButtonText={t('spawnAgentCancelBtn')}
          primaryButtonDisabled={agentDeleteSubmitting}
          onRequestClose={() => { if (!agentDeleteSubmitting) { setAgentDeleteError(null); setDeletingAgent(null); } }}
          onRequestSubmit={() => void handleConfirmDeleteAgent()}
        >
          {agentDeleteError && (
            <InlineNotification kind="error" lowContrast title={tc('errorTitle')} subtitle={agentDeleteError} onCloseButtonClick={() => setAgentDeleteError(null)} />
          )}
          <p className="cb-text-secondary">{t('settingsDeleteAgentConfirmBody', { address: deletingAgent.address })}</p>
        </Modal>
      )}

      {deletingAllArchivedOpen && (
        <Modal
          open
          danger
          size="sm"
          modalHeading={t('settingsDeleteArchivedConfirmTitle')}
          primaryButtonText={t('settingsDeleteAgentBtn')}
          secondaryButtonText={t('spawnAgentCancelBtn')}
          primaryButtonDisabled={agentDeleteSubmitting}
          onRequestClose={() => { if (!agentDeleteSubmitting) { setAgentDeleteError(null); setDeletingAllArchivedOpen(false); } }}
          onRequestSubmit={() => void handleConfirmDeleteAllArchived()}
        >
          {agentDeleteError && (
            <InlineNotification kind="error" lowContrast title={tc('errorTitle')} subtitle={agentDeleteError} onCloseButtonClick={() => setAgentDeleteError(null)} />
          )}
          <p className="cb-text-secondary">{t('settingsDeleteArchivedConfirmBody', { count: archivedAgents.length })}</p>
        </Modal>
      )}

    </div>
  );
});

interface SecretTableRowProps {
  sec: UserSecret;
  isExpanded: boolean;
  expandRowId: string;
  detail: SecretAccessDetail | undefined;
  isLoadingDetail: boolean;
  loadError: string | null;
  onRetryLoad: () => void;
  onToggleExpand: () => void;
  onEdit: () => void;
  onDelete: () => void;
  onRevokeLease: (leaseId: string) => void;
}

function SecretTableRow({ sec, isExpanded, expandRowId, detail, isLoadingDetail, loadError, onRetryLoad, onToggleExpand, onEdit, onDelete, onRevokeLease }: SecretTableRowProps) {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const expandLabel = t('settingsSecretsExpandAria', { name: sec.name });
  const renderGrantStatus = (lease: SecretLease) => {
    const meta = LEASE_STATUS_META[lease.status] ?? LEASE_STATUS_META.expired;
    return <IconIndicator kind={meta.kind} label={t(meta.key)} />;
  };

  return (
    <>
      <TableExpandRow aria-label={expandLabel} aria-controls={expandRowId} expandHeader="secret-expand-header" expandIconDescription={expandLabel} isExpanded={isExpanded} onExpand={onToggleExpand}>
        <TableCell>
          <span className="cb-secret-name-cell">
            <span className="cb-secret-key-chip"><Locked size={14} aria-hidden="true" /><span>${sec.name}</span></span>
            {sec.needsUpdate && <Tag type="red" size="sm">{t('settingsSecretsNeedsUpdateTag')}</Tag>}
          </span>
        </TableCell>
        <TableCell>{sec.description ? <span className="cb-text-secondary">{sec.description}</span> : <span className="cb-text-helper">—</span>}</TableCell>
        <TableCell><Tag type={sec.activeLeaseCount > 0 ? 'green' : 'cool-gray'} size="sm">{sec.activeLeaseCount} / {sec.totalLeaseCount}</Tag></TableCell>
        <TableCell><span className="cb-mono-meta">{sec.totalAccessCount}</span></TableCell>
        <TableCell>
          {sec.lastAccessedAt ? <time className="cb-mono-meta">{formatLocalDateTime(sec.lastAccessedAt)}</time> : <span className="cb-text-helper">{t('settingsSecretsNeverAccessed')}</span>}
        </TableCell>
        <TableCell><time className="cb-mono-meta">{formatLocalDateTime(sec.updatedAt)}</time></TableCell>
        <TableCell>
          <div className="cb-secret-row-actions">
            <IconButton kind="ghost" size="sm" label={t('settingsSecretsEditBtn')} onClick={onEdit}><Edit size={16} /></IconButton>
            <IconButton kind="danger--ghost" size="sm" label={t('settingsSecretsDeleteBtn')} onClick={onDelete}><TrashCan size={16} /></IconButton>
          </div>
        </TableCell>
      </TableExpandRow>

      {isExpanded && (
        <TableExpandedRow id={expandRowId} colSpan={8}>
          <div className="cb-secret-expanded-pane" data-testid={`secret-detail-${sec.name}`}>
            {loadError && !isLoadingDetail && (
              <div className="cb-inline-flex">
                <InlineNotification kind="error" lowContrast title={tc('errorTitle')} subtitle={loadError} hideCloseButton />
                <Button kind="ghost" size="sm" onClick={onRetryLoad}>{t('panelErrorBoundaryRetryBtn')}</Button>
              </div>
            )}
            {isLoadingDetail && !detail ? (
              <p className="cb-text-helper">{t('settingsSecretsAuditLoading')}</p>
            ) : loadError && !detail ? null : (
              <>
                <div className="cb-secret-audit-section">
                  <h4 className="cb-secret-audit-heading">{t('settingsSecretsLeasesTitle', { count: detail?.leases.length ?? 0 })}</h4>
                  <p className="cb-text-secondary">{t('settingsSecretsGrantRules')}</p>
                  {detail && detail.leases.length > 0 ? (
                    <div className="cb-secret-audit-table-wrap">
                      <Table size="sm" aria-label={t('settingsSecretsLeasesTitle', { count: detail.leases.length })}>
                        <TableHead>
                          <TableRow>
                            {(['settingsSecretsLeaseColStatus', 'settingsSecretsGrantThread', 'settingsSecretsColName', 'settingsSecretsLeaseColUsage', 'settingsSecretsLeaseColTtl', 'settingsSecretsLeaseColExpires', 'settingsSecretsLeaseColCreated', 'settingsSecretsLeaseColAction'] as const).map((k) => (
                              <TableHeader key={k}>{t(k)}</TableHeader>
                            ))}
                          </TableRow>
                        </TableHead>
                        <TableBody>
                          {detail.leases.map((lease) => (
                            <TableRow key={lease.id}>
                              <TableCell>{renderGrantStatus(lease)}</TableCell>
                              <TableCell><span className="cb-mono-meta">{grantLocation(lease)}</span></TableCell>
                              <TableCell><span className="cb-mono-meta">{lease.secretName}@{parseIdentityAddress(sec.ownerAddress).site}{lease.secretVersion ? ` · v${lease.secretVersion}` : ''}</span></TableCell>
                              <TableCell><span className="cb-mono-meta">{lease.usedCount} / {lease.maxUses}</span></TableCell>
                              <TableCell><span className="cb-mono-meta">{lease.ttlSpec || '—'}</span></TableCell>
                              <TableCell><time className="cb-mono-meta">{formatLocalDateTime(lease.expiresAt)}</time></TableCell>
                              <TableCell><time className="cb-mono-meta">{formatLocalDateTime(lease.createdAt)}</time></TableCell>
                              <TableCell>
                                {lease.status === 'active' || lease.status === 'pending' ? (
                                  <Button kind="danger--ghost" size="sm" renderIcon={StopOutline} onClick={() => onRevokeLease(lease.id)}>{t('settingsSecretsLeaseRevokeBtn')}</Button>
                                ) : <span className="cb-text-helper">—</span>}
                              </TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    </div>
                  ) : <p className="cb-text-helper">{t('settingsSecretsLeasesEmpty')}</p>}
                </div>

                <div className="cb-secret-audit-section">
                  <h4 className="cb-secret-audit-heading">{t('settingsSecretsAccessTitle', { count: detail?.accesses.length ?? 0 })}</h4>
                  {detail && detail.accesses.length > 0 ? (
                    <div className="cb-secret-audit-table-wrap">
                      <Table size="sm" aria-label={t('settingsSecretsColAccesses')}>
                        <TableHead>
                          <TableRow>
                            {(['settingsSecretsAccessColTime', 'settingsSecretsAccessColAgent', 'settingsSecretsRequester', 'settingsSecretsGrantThread', 'settingsSecretsAccessColWorker', 'settingsSecretsAccessColHarness', 'settingsSecretsAccessColIp', 'settingsSecretsAccessColTurn', 'settingsSecretsAccessColQuota'] as const).map((k) => (
                              <TableHeader key={k}>{t(k)}</TableHeader>
                            ))}
                          </TableRow>
                        </TableHead>
                        <TableBody>
                          {detail.accesses.map((acc) => (
                            <TableRow key={acc.id}>
                              <TableCell><time className="cb-mono-meta">{formatLocalDateTime(acc.accessedAt)}</time></TableCell>
                              <TableCell><IdentityBadge address={acc.agentAddress} alwaysFull /></TableCell>
                              <TableCell>{acc.requesterAddress ? <IdentityBadge address={acc.requesterAddress} alwaysFull /> : '—'}</TableCell>
                              <TableCell><span className="cb-mono-meta">{grantLocation(acc)}</span></TableCell>
                              <TableCell><span className="cb-mono-meta">{acc.siteId ? `${acc.siteId}/` : ''}{acc.workerId}</span></TableCell>
                              <TableCell><Tag type="cyan" size="sm">{acc.harness}</Tag></TableCell>
                              <TableCell><span className="cb-mono-meta">{acc.sourceIp}</span></TableCell>
                              <TableCell><span className="cb-mono-meta">{acc.turnId.slice(0, 8)}{acc.userAgent ? ` · ${acc.userAgent}` : ''}</span></TableCell>
                              <TableCell><span className="cb-mono-meta">{acc.leaseUsedCount} / {acc.leaseMaxUses}</span></TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    </div>
                  ) : <p className="cb-text-helper">{t('settingsSecretsAccessEmpty')}</p>}
                </div>
                {detail?.events?.length ? <SecretTimeline events={detail.events} /> : null}
              </>
            )}
          </div>
        </TableExpandedRow>
      )}
    </>
  );
}

function SecretTimeline({ events }: { events: SecretAuditEvent[] }) {
  const t = useSliceT(SHELL_MESSAGES);
  return (
    <section className="cb-secret-audit-section">
      <h4 className="cb-secret-audit-heading">{t('settingsSecretsAuditTitle')}</h4>
      <p className="cb-text-secondary">{t('settingsSecretsAuditHint')}</p>
      <div className="cb-secret-audit-table-wrap">
        <Table size="sm" aria-label={t('settingsSecretsAuditTitle')}>
          <TableHead>
            <TableRow>
              {(['settingsSecretsAccessColTime', 'settingsSecretsEvent', 'settingsSecretsActor',
                'settingsSecretsGrantThread', 'settingsSecretsSites', 'settingsSecretsRequester',
                'settingsSecretsSteering', 'settingsSecretsAccessColTurn'] as const).map((key) => (
                <TableHeader key={key}>{t(key)}</TableHeader>
              ))}
            </TableRow>
          </TableHead>
          <TableBody>
            {events.map((event) => (
              <TableRow key={event.id}>
                <TableCell><time dateTime={event.at}>{formatLocalDateTime(event.at)}</time></TableCell>
                <TableCell>
                  {t(event.outcome === 'denied' ? 'secretEventDenied' : EVENT_LABEL[event.kind])}
                  <div className="cb-mono-meta">${event.secretName}@{event.siteId}{event.secretVersion ? ` · v${event.secretVersion}` : ''}</div>
                </TableCell>
                <TableCell>{event.actorAddress || '—'}</TableCell>
                <TableCell>{grantLocation(event)}</TableCell>
                <TableCell>
                  {event.kind === 'sites_changed' && `${event.previousAllowedSites.join(', ') || '—'} → `}
                  {event.allowedSites.join(', ') || '—'}
                </TableCell>
                <TableCell>{event.turnInitiator || '—'}</TableCell>
                <TableCell>{event.steeringParticipants.join(', ') || '—'}</TableCell>
                <TableCell className="cb-mono-meta">{event.turnId
                  ? [event.executingSite, event.turnId, event.attemptId].filter(Boolean).join(' / ') : '—'}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </div>
    </section>
  );
}
