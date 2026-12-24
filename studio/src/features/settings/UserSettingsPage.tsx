import { useCallback, useEffect, useState } from 'react';
import {
  Button,
  Column,
  Grid,
  InlineNotification,
  Layer,
  Modal,
  PasswordInput,
  RadioTile,
  Select,
  SelectItem,
  StructuredListBody,
  StructuredListCell,
  StructuredListHead,
  StructuredListRow,
  StructuredListWrapper,
  Tab,
  TabList,
  TabPanel,
  TabPanels,
  Table,
  TableBody,
  TableCell,
  TableContainer,
  TableExpandHeader,
  TableExpandRow,
  TableExpandedRow,
  TableHead,
  TableHeader,
  TableRow,
  TableToolbar,
  TableToolbarContent,
  TableToolbarSearch,
  Tabs,
  Tag,
  TextArea,
  TextInput,
  Tile,
  TileGroup,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import {
  Add,
  Archive,
  ArrowLeft,
  Edit,
  Locked,
  Moon,
  RecentlyViewed,
  StopOutline,
  Sun,
  Translate,
  TrashCan,
} from '@carbon/icons-react';
import { NoDataEmptyState, PageHeader } from '@carbon/ibm-products';
import { useStudio } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import {
  formatVisibleName,
  prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import type {
  ResourceShare,
  ResourceSharePolicy,
  SecretAccessDetail,
  SecretLease,
  UserSecret,
} from '../../types/models';
import '../dashboard/dashboard.scss';

const SHARE_POLICIES: ResourceSharePolicy[] = [
  'always_ask',
  '1d',
  '1w',
  '1m',
  '3m',
  '1y',
  'permanent',
];

const SETTINGS_SECTIONS = [
  'general',
  'secrets',
  'resources',
  'resources-history',
] as const;

const SECRET_NAME_RE = /^[A-Za-z_][A-Za-z0-9_]{0,63}$/;

function sameAddr(a?: string | null, b?: string | null): boolean {
  if (!a || !b) return false;
  const pa = parseIdentityAddress(a);
  const pb = parseIdentityAddress(b);
  if (pa.canonical === pb.canonical) return true;
  if (pa.uuid && pb.uuid) return pa.canonical === pb.canonical;
  return (
    pa.shortAtSite.toLowerCase() === pb.shortAtSite.toLowerCase() &&
    pa.shortAtSite.includes('@')
  );
}

function isShareExpired(share: ResourceShare): boolean {
  if (!share.expiresAt) return false;
  const ms = Date.parse(share.expiresAt);
  return !Number.isNaN(ms) && ms <= Date.now();
}

export function UserSettingsPage() {
  const { locale, setLocale, tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const tp = useSliceT(PANEL_MESSAGES);
  const {
    centerView,
    settingsSection,
    theme,
    setTheme,
    viewer,
    getIdentity,
    sites,
    identities,
    workerResources,
    resourceShares,
    approvalHistory,
    secrets,
    openDashboard,
    openUserSettings,
    openThread,
    spawnAndOpenAgentProfile,
    archiveAgent,
    setResourceSharePolicy,
    createUserSecret,
    updateUserSecret,
    deleteUserSecret,
    fetchUserSecretAccesses,
    revokeSecretLease,
  } = useStudio();

  const [secretFilter, setSecretFilter] = useState('');
  const [expandedSecretIds, setExpandedSecretIds] = useState<Record<string, boolean>>({});
  const [secretDetailsById, setSecretDetailsById] = useState<
    Record<string, SecretAccessDetail | undefined>
  >({});
  const [loadingDetailById, setLoadingDetailById] = useState<Record<string, boolean>>({});
  const [secretBannerError, setSecretBannerError] = useState<string | null>(null);

  // Add / Edit Secret Modal state
  const [secretModalOpen, setSecretModalOpen] = useState(false);
  const [editingSecret, setEditingSecret] = useState<UserSecret | null>(null);
  const [formName, setFormName] = useState('');
  const [formDesc, setFormDesc] = useState('');
  const [formValue, setFormValue] = useState('');
  const [formError, setFormError] = useState<string | null>(null);
  const [formSubmitting, setFormSubmitting] = useState(false);

  // Delete confirmation modal state
  const [deletingSecret, setDeletingSecret] = useState<UserSecret | null>(null);
  const [deleteSubmitting, setDeleteSubmitting] = useState(false);

  const loadSecretDetail = useCallback(
    async (secretId: string) => {
      setLoadingDetailById((prev) => ({ ...prev, [secretId]: true }));
      const res = await fetchUserSecretAccesses(secretId);
      setLoadingDetailById((prev) => ({ ...prev, [secretId]: false }));
      if (res.detail) {
        setSecretDetailsById((prev) => ({ ...prev, [secretId]: res.detail }));
      } else if (res.error) {
        setSecretBannerError(res.error);
      }
    },
    [fetchUserSecretAccesses],
  );

  // Refresh any currently expanded secret's detail when live access counts change over SSE.
  useEffect(() => {
    for (const sec of secrets) {
      if (expandedSecretIds[sec.id]) {
        void loadSecretDetail(sec.id);
      }
    }
  }, [secrets, expandedSecretIds, loadSecretDetail]);

  if (centerView !== 'settings') return null;

  const illustrationTheme = theme === 'dark' ? 'dark' : 'light';
  const info = getIdentity(viewer);
  const viewerParsed = parseIdentityAddress(info?.address ?? viewer);
  const siteId = info?.site ?? viewerParsed.site;
  const siteInfo = sites.find((s) => s.id === siteId);

  const policyLabel = (policy: string | undefined): string => {
    switch (policy) {
      case '1d':
        return t('settingsResPolicy1d');
      case '1w':
        return t('settingsResPolicy1w');
      case '1m':
        return t('settingsResPolicy1m');
      case '3m':
        return t('settingsResPolicy3m');
      case '1y':
        return t('settingsResPolicy1y');
      case 'permanent':
        return t('settingsResPolicyPermanent');
      case 'always_ask':
      default:
        return t('settingsResPolicyAlwaysAsk');
    }
  };

  const leaseStatusTag = (lease: SecretLease) => {
    switch (lease.status) {
      case 'active':
        return (
          <Tag type="green" size="sm">
            {t('settingsSecretsLeaseStatusActive')}
          </Tag>
        );
      case 'exhausted':
        return (
          <Tag type="purple" size="sm">
            {t('settingsSecretsLeaseStatusExhausted')}
          </Tag>
        );
      case 'revoked':
        return (
          <Tag type="red" size="sm">
            {t('settingsSecretsLeaseStatusRevoked')}
          </Tag>
        );
      case 'expired':
      default:
        return (
          <Tag type="cool-gray" size="sm">
            {t('settingsSecretsLeaseStatusExpired')}
          </Tag>
        );
    }
  };

  const openAddSecretModal = () => {
    setEditingSecret(null);
    setFormName('');
    setFormDesc('');
    setFormValue('');
    setFormError(null);
    setSecretModalOpen(true);
  };

  const openEditSecretModal = (sec: UserSecret) => {
    setEditingSecret(sec);
    setFormName(sec.name);
    setFormDesc(sec.description);
    setFormValue('');
    setFormError(null);
    setSecretModalOpen(true);
  };

  const handleSaveSecret = async () => {
    const trimmedName = formName.trim();
    if (!SECRET_NAME_RE.test(trimmedName)) {
      setFormError(t('settingsSecretsNameHint'));
      return;
    }
    if (!editingSecret && !formValue.trim()) {
      setFormError(t('settingsSecretsValueLabel'));
      return;
    }
    setFormSubmitting(true);
    setFormError(null);
    const res = editingSecret
      ? await updateUserSecret(editingSecret.id, {
          name: trimmedName,
          description: formDesc.trim(),
          ...(formValue.trim() ? { value: formValue } : {}),
        })
      : await createUserSecret({
          name: trimmedName,
          description: formDesc.trim(),
          value: formValue,
        });
    setFormSubmitting(false);
    if (res.error) {
      setFormError(res.error);
      return;
    }
    setFormValue('');
    setSecretModalOpen(false);
  };

  const handleConfirmDeleteSecret = async () => {
    if (!deletingSecret) return;
    setDeleteSubmitting(true);
    const targetId = deletingSecret.id;
    const res = await deleteUserSecret(targetId);
    setDeleteSubmitting(false);
    if (res.error) {
      setSecretBannerError(res.error);
    } else {
      setExpandedSecretIds((prev) => {
        const next = { ...prev };
        delete next[targetId];
        return next;
      });
    }
    setDeletingSecret(null);
  };

  const toggleExpandSecret = (secretId: string) => {
    const nextOpen = !expandedSecretIds[secretId];
    setExpandedSecretIds((prev) => ({ ...prev, [secretId]: nextOpen }));
    if (nextOpen) {
      void loadSecretDetail(secretId);
    }
  };

  const handleRevokeLease = async (secretId: string, leaseId: string) => {
    const res = await revokeSecretLease(leaseId);
    if (res.error) {
      setSecretBannerError(res.error);
      return;
    }
    await loadSecretDetail(secretId);
  };

  const filteredSecrets = secrets.filter((sec) => {
    const q = secretFilter.trim().toLowerCase();
    if (!q) return true;
    return (
      sec.name.toLowerCase().includes(q) ||
      sec.description.toLowerCase().includes(q)
    );
  });

  const myAgents = identities.filter(
    (id) =>
      id.kind === 'agent' &&
      (sameAddr(id.creator, viewer) || (!id.creator && id.site === siteId)),
  );

  const myShares = resourceShares.filter((s) =>
    sameAddr(s.grantorAddress, viewer),
  );
  const sharesByResource = new Map<string, ResourceShare[]>();
  for (const share of myShares) {
    const cur = sharesByResource.get(share.resourceAddress) ?? [];
    cur.push(share);
    sharesByResource.set(share.resourceAddress, cur);
  }
  const resourceGroups = Array.from(sharesByResource.entries()).sort(([a], [b]) =>
    a.localeCompare(b),
  );

  const sortedApprovals = [...approvalHistory].sort((a, b) =>
    b.createdAt.localeCompare(a.createdAt),
  );

  const selectedTabIndex = Math.max(
    0,
    SETTINGS_SECTIONS.indexOf(settingsSection),
  );

  return (
    <div className="gl-dashboard" data-testid="user-settings-page">
      <PageHeader
        className="cb-page-header"
        fullWidthGrid
        breadcrumbs={[
          {
            key: 'dashboard',
            label: t('topbarDashboard'),
            href: '/',
            ...({
              onClick: (e: React.MouseEvent<HTMLElement>) => {
                e.preventDefault();
                openDashboard();
              },
            } as Record<string, unknown>),
          },
        ]}
        breadcrumbOverflowAriaLabel={t('topbarNavAria')}
        title={t('settingsTitle')}
        subtitle={
          <span className="cb-inline-flex">
            <span>{t('settingsSubtitlePrefix')}</span>
            <IdentityBadge address={viewer} alwaysFull />
          </span>
        }
      />

      <Tabs
        selectedIndex={selectedTabIndex}
        onChange={({ selectedIndex }) => {
          const next = SETTINGS_SECTIONS[selectedIndex] ?? 'general';
          openUserSettings(next);
        }}
      >
        <div className="cb-settings-tabs-bar">
          <Grid fullWidth>
            <Column sm={4} md={8} lg={16}>
              <TabList aria-label={t('settingsTitle')}>
                <Tab>{t('settingsTabGeneral')}</Tab>
                <Tab>
                  {t('settingsTabSecrets')}
                  {secrets.length > 0 ? ` (${secrets.length})` : ''}
                </Tab>
                <Tab>
                  {t('settingsTabResources')}
                  {myShares.length > 0 ? ` (${myShares.length})` : ''}
                </Tab>
                <Tab>
                  {t('settingsTabApprovals')}
                  {sortedApprovals.length > 0
                    ? ` (${sortedApprovals.length})`
                    : ''}
                </Tab>
              </TabList>
            </Column>
          </Grid>
        </div>

        <TabPanels>
          {/* Tab 1: General Preferences & Spawned Agents */}
          <TabPanel className="cb-settings-tab-panel">
            <div className="cb-settings-panel-stack">
              {/* Logical Group 1: Signed-in Identity Profile */}
              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={8} lg={16}>
                  <section aria-labelledby="settings-profile-heading">
                    <div className="cb-section-header">
                      <h2
                        id="settings-profile-heading"
                        className="cb-section-title"
                      >
                        {t('settingsProfileSection')}
                      </h2>
                    </div>

                    <Tile className="cb-profile-tile">
                      <Avatar address={viewer} size="xl" />
                      <div className="cb-profile-info">
                        <div className="cb-profile-name-row">
                          <h3 className="cb-profile-name">
                            {info?.displayName ?? formatVisibleName(viewer)}
                          </h3>
                          <IdentityBadge address={viewer} alwaysFull />
                        </div>
                        {viewerParsed.uuid && (
                          <div className="cb-mono-meta">
                            ~{viewerParsed.uuid}
                          </div>
                        )}
                        <div className="cb-text-secondary">
                          {t('settingsRoleLabel')}:{' '}
                          {info?.role ?? 'Collaborator'}
                          {siteInfo && (
                            <>
                              {' · '}
                              {t('settingsHomeSite')}: {siteInfo.label}{' '}
                              <span className="cb-mono-meta">
                                ({siteInfo.id})
                              </span>
                            </>
                          )}
                        </div>
                      </div>
                    </Tile>
                  </section>
                </Column>
              </Grid>

              {/* Logical Group 2: Theme & Language RadioTile Groups (IBM 2x Default Grid 8+8) */}
              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={4} lg={8}>
                  <Tile className="cb-settings-card">
                    <div>
                      <h2 className="cb-section-title">
                        {t('settingsAppearanceSection')}
                      </h2>
                      <p className="cb-section-subtitle">
                        {t('settingsThemeDesc')}
                      </p>
                    </div>

                    <Layer>
                      <TileGroup
                        name="studio-theme-group"
                        legend={t('settingsAppearanceSection')}
                        valueSelected={theme}
                        onChange={(selection) => {
                          if (selection === 'light' || selection === 'dark') {
                            setTheme(selection);
                          }
                        }}
                      >
                        <RadioTile
                          id="theme-option-light"
                          value="light"
                          checked={theme === 'light'}
                        >
                          <div className="cb-option-tile-head">
                            <Sun size={16} aria-hidden="true" />
                            <span>{t('settingsThemeLightTitle')}</span>
                          </div>
                          <span className="cb-option-tile-desc">
                            {t('settingsThemeLightDesc')}
                          </span>
                        </RadioTile>

                        <RadioTile
                          id="theme-option-dark"
                          value="dark"
                          checked={theme === 'dark'}
                        >
                          <div className="cb-option-tile-head">
                            <Moon size={16} aria-hidden="true" />
                            <span>{t('settingsThemeDarkTitle')}</span>
                          </div>
                          <span className="cb-option-tile-desc">
                            {t('settingsThemeDarkDesc')}
                          </span>
                        </RadioTile>
                      </TileGroup>
                    </Layer>
                  </Tile>
                </Column>

                <Column sm={4} md={4} lg={8}>
                  <Tile className="cb-settings-card">
                    <div>
                      <h2 className="cb-section-title">
                        {t('settingsLanguageSection')}
                      </h2>
                      <p className="cb-section-subtitle">
                        {t('settingsLanguageDesc')}
                      </p>
                    </div>

                    <Layer>
                      <TileGroup
                        name="studio-locale-group"
                        legend={t('settingsLanguageSection')}
                        valueSelected={locale}
                        onChange={(selection) => {
                          if (selection === 'zh-CN' || selection === 'en') {
                            setLocale(selection);
                          }
                        }}
                      >
                        <RadioTile
                          id="locale-option-zh"
                          value="zh-CN"
                          checked={locale === 'zh-CN'}
                        >
                          <div className="cb-option-tile-head">
                            <Translate size={16} aria-hidden="true" />
                            <span>{t('settingsLangZhTitle')}</span>
                          </div>
                          <span className="cb-option-tile-desc">
                            {t('settingsLangZhDesc')}
                          </span>
                        </RadioTile>

                        <RadioTile
                          id="locale-option-en"
                          value="en"
                          checked={locale === 'en'}
                        >
                          <div className="cb-option-tile-head">
                            <Translate size={16} aria-hidden="true" />
                            <span>{t('settingsLangEnTitle')}</span>
                          </div>
                          <span className="cb-option-tile-desc">
                            {t('settingsLangEnDesc')}
                          </span>
                        </RadioTile>
                      </TileGroup>
                    </Layer>
                  </Tile>
                </Column>
              </Grid>

              {/* Logical Group 3: Spawned Agent Mailboxes */}
              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={8} lg={16}>
                  <section aria-labelledby="settings-agents-heading">
                    <div className="cb-section-header">
                      <div>
                        <div className="cb-section-title-group">
                          <h2
                            id="settings-agents-heading"
                            className="cb-section-title"
                          >
                            {t('settingsSpawnedAgentsHeading')}
                          </h2>
                          <Tag type="cool-gray" size="sm">
                            {myAgents.length}
                          </Tag>
                        </div>
                        <p className="cb-section-subtitle">
                          {t('settingsSpawnedAgentsDesc')}
                        </p>
                      </div>

                      <div className="cb-section-actions">
                        <Button
                          kind="primary"
                          size="sm"
                          renderIcon={Add}
                          onClick={(e) => {
                            void spawnAndOpenAgentProfile(e.currentTarget);
                          }}
                        >
                          {t('settingsSpawnAgentBtn').replace(/^\+\s*/, '')}
                        </Button>
                      </div>
                    </div>

                    {myAgents.length > 0 ? (
                      <div className="cb-table-wrap">
                        <StructuredListWrapper isCondensed>
                          <StructuredListHead>
                            <StructuredListRow head>
                              <StructuredListCell head>
                                {tc('kindAgent')}
                              </StructuredListCell>
                              <StructuredListCell head>
                                {t('spawnAgentModelLabel')}
                              </StructuredListCell>
                              <StructuredListCell head>
                                {t('sidebarThreads')}
                              </StructuredListCell>
                              <StructuredListCell head>
                                {tc('statusActive')}
                              </StructuredListCell>
                              <StructuredListCell head>
                                {t('topbarSettings')}
                              </StructuredListCell>
                            </StructuredListRow>
                          </StructuredListHead>
                          <StructuredListBody>
                            {myAgents.map((agent) => {
                              const isArchived = Boolean(
                                agent.archived || agent.status === 'archived',
                              );
                              return (
                                <StructuredListRow key={agent.address}>
                                  <StructuredListCell>
                                    <span className="cb-inline-flex">
                                      <Avatar address={agent.address} size="sm" />
                                      <IdentityBadge
                                        address={agent.address}
                                        alwaysFull
                                      />
                                    </span>
                                  </StructuredListCell>
                                  <StructuredListCell>
                                    <span className="cb-mono-meta">
                                      {agent.harness ?? 'agent'} ·{' '}
                                      {agent.model ?? '-'}
                                    </span>
                                  </StructuredListCell>
                                  <StructuredListCell>
                                    {agent.originThreadId ? (
                                      <Button
                                        kind="ghost"
                                        size="sm"
                                        onClick={() =>
                                          openThread(agent.originThreadId!)
                                        }
                                      >
                                        #{agent.originThreadIid ?? '?'}
                                        {agent.originThreadTitle
                                          ? ` ${agent.originThreadTitle}`
                                          : ''}
                                      </Button>
                                    ) : (
                                      <span className="cb-text-helper">—</span>
                                    )}
                                  </StructuredListCell>
                                  <StructuredListCell>
                                    <IconIndicator
                                      kind={
                                        isArchived ? 'failed' : 'succeeded'
                                      }
                                      label={
                                        isArchived
                                          ? tp('archivedBadge')
                                          : tc('statusActive')
                                      }
                                    />
                                  </StructuredListCell>
                                  <StructuredListCell>
                                    {!isArchived ? (
                                      <Button
                                        kind="danger--ghost"
                                        size="sm"
                                        renderIcon={Archive}
                                        onClick={() =>
                                          archiveAgent(agent.address)
                                        }
                                      >
                                        {tp('archiveAgentBtn')}
                                      </Button>
                                    ) : (
                                      <span className="cb-text-helper">
                                        {tp('archivedBadge')}
                                      </span>
                                    )}
                                  </StructuredListCell>
                                </StructuredListRow>
                              );
                            })}
                          </StructuredListBody>
                        </StructuredListWrapper>
                      </div>
                    ) : (
                      <Tile className="cb-empty-tile">
                        <NoDataEmptyState
                          size="sm"
                          illustrationTheme={illustrationTheme}
                          title={t('settingsSpawnedAgentsHeading')}
                          subtitle={t('settingsNoSpawnedAgents')}
                        />
                      </Tile>
                    )}
                  </section>
                </Column>
              </Grid>
            </div>
          </TabPanel>

          {/* Tab 2: Encrypted User Secrets & Leased Capability Audit Logs */}
          <TabPanel className="cb-settings-tab-panel">
            <div className="cb-settings-panel-stack">
              {secretBannerError && (
                <Grid fullWidth className="cb-grid-default">
                  <Column sm={4} md={8} lg={16}>
                    <InlineNotification
                      kind="error"
                      lowContrast
                      title={t('settingsTabSecrets')}
                      subtitle={secretBannerError}
                      onCloseButtonClick={() => setSecretBannerError(null)}
                    />
                  </Column>
                </Grid>
              )}

              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={8} lg={16}>
                  <section aria-labelledby="settings-secrets-heading">
                    {secrets.length === 0 ? (
                      <>
                        <div className="cb-section-header">
                          <div>
                            <div className="cb-section-title-group">
                              <h2
                                id="settings-secrets-heading"
                                className="cb-section-title"
                              >
                                {t('settingsSecretsHeading')}
                              </h2>
                              <Tag type="cool-gray" size="sm">
                                0
                              </Tag>
                            </div>
                            <p className="cb-section-subtitle">
                              {t('settingsSecretsDesc')}
                            </p>
                          </div>
                          <div className="cb-section-actions">
                            <Button
                              kind="primary"
                              size="sm"
                              renderIcon={Add}
                              onClick={openAddSecretModal}
                            >
                              {t('settingsSecretsAddBtn')}
                            </Button>
                          </div>
                        </div>

                        <Tile className="cb-empty-tile">
                          <NoDataEmptyState
                            size="sm"
                            illustrationTheme={illustrationTheme}
                            title={t('settingsSecretsEmptyTitle')}
                            subtitle={t('settingsSecretsEmptyDesc')}
                            action={
                              <Button
                                kind="primary"
                                size="sm"
                                renderIcon={Add}
                                onClick={openAddSecretModal}
                              >
                                {t('settingsSecretsAddBtn')}
                              </Button>
                            }
                          />
                        </Tile>
                      </>
                    ) : (
                      <TableContainer
                        title={t('settingsSecretsHeading')}
                        description={t('settingsSecretsDesc')}
                      >
                        <TableToolbar>
                          <TableToolbarContent>
                            <TableToolbarSearch
                              persistent
                              placeholder={t('settingsSecretsSearchPlaceholder')}
                              value={secretFilter}
                              onChange={(e) => {
                                if (typeof e === 'string') {
                                  setSecretFilter(e);
                                } else if (e && 'target' in e) {
                                  setSecretFilter(e.target.value);
                                }
                              }}
                            />
                            <Button
                              kind="primary"
                              renderIcon={Add}
                              onClick={openAddSecretModal}
                            >
                              {t('settingsSecretsAddBtn')}
                            </Button>
                          </TableToolbarContent>
                        </TableToolbar>

                        <Table aria-label={t('settingsSecretsHeading')} size="lg">
                          <TableHead>
                            <TableRow>
                              <TableExpandHeader id="secret-expand-header" />
                              <TableHeader>{t('settingsSecretsColName')}</TableHeader>
                              <TableHeader>{t('settingsSecretsColDesc')}</TableHeader>
                              <TableHeader>{t('settingsSecretsColLeases')}</TableHeader>
                              <TableHeader>{t('settingsSecretsColAccesses')}</TableHeader>
                              <TableHeader>{t('settingsSecretsColLastAccess')}</TableHeader>
                              <TableHeader>{t('settingsSecretsColUpdated')}</TableHeader>
                              <TableHeader>{t('settingsSecretsColActions')}</TableHeader>
                            </TableRow>
                          </TableHead>
                          <TableBody>
                            {filteredSecrets.map((sec) => {
                              const isExpanded = Boolean(expandedSecretIds[sec.id]);
                              const detail = secretDetailsById[sec.id];
                              const isLoadingDetail = Boolean(loadingDetailById[sec.id]);
                              const expandRowId = `secret-expanded-${sec.id}`;

                              return (
                                <FragmentRow
                                  key={sec.id}
                                  sec={sec}
                                  isExpanded={isExpanded}
                                  expandRowId={expandRowId}
                                  detail={detail}
                                  isLoadingDetail={isLoadingDetail}
                                  leaseStatusTag={leaseStatusTag}
                                  onToggleExpand={() => toggleExpandSecret(sec.id)}
                                  onEdit={() => openEditSecretModal(sec)}
                                  onDelete={() => setDeletingSecret(sec)}
                                  onRevokeLease={(leaseId) => {
                                    void handleRevokeLease(sec.id, leaseId);
                                  }}
                                />
                              );
                            })}
                          </TableBody>
                        </Table>
                      </TableContainer>
                    )}
                  </section>
                </Column>
              </Grid>
            </div>
          </TabPanel>

          {/* Tab 3: Resource Consumer Access Control */}
          <TabPanel className="cb-settings-tab-panel">
            <div className="cb-settings-panel-stack">
              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={8} lg={16}>
                  <section aria-labelledby="settings-resources-heading">
                    <div className="cb-section-header">
                      <div>
                        <div className="cb-section-title-group">
                          <h2
                            id="settings-resources-heading"
                            className="cb-section-title"
                          >
                            {t('settingsResHeading')}
                          </h2>
                          <Tag type="cool-gray" size="sm">
                            {myShares.length}
                          </Tag>
                        </div>
                        <p className="cb-section-subtitle">
                          {t('settingsResDesc')}
                        </p>
                      </div>

                      <div className="cb-section-actions">
                        <Button
                          kind="tertiary"
                          size="sm"
                          renderIcon={RecentlyViewed}
                          onClick={() => openUserSettings('resources-history')}
                        >
                          {t('settingsOpenHistoryBtn', {
                            count: sortedApprovals.length,
                          })}
                        </Button>
                      </div>
                    </div>

                    {resourceGroups.length > 0 ? (
                      <div className="cb-resource-group-list">
                        {resourceGroups.map(([resourceAddr, groupShares]) => {
                          const resIdentity = getIdentity(resourceAddr);
                          const workerMeta = workerResources.find((w) =>
                            sameAddr(w.address, resourceAddr),
                          );
                          return (
                            <Tile
                              key={resourceAddr}
                              className="cb-resource-group-tile"
                            >
                              <div className="cb-resource-group-head">
                                <div className="cb-inline-flex">
                                  {resIdentity ? (
                                    <IdentityBadge
                                      address={resourceAddr}
                                      alwaysFull
                                    />
                                  ) : (
                                    <strong className="mono">
                                      {workerMeta
                                        ? `${workerMeta.name} (${workerMeta.harness}@${workerMeta.site})`
                                        : resourceAddr}
                                    </strong>
                                  )}
                                  {resIdentity?.harness && (
                                    <span className="cb-mono-meta">
                                      {resIdentity.harness}
                                      {resIdentity.model
                                        ? ` · ${resIdentity.model}`
                                        : ''}
                                    </span>
                                  )}
                                </div>
                                <Tag type="blue" size="sm">
                                  {t('settingsResOwnerNote')}
                                </Tag>
                              </div>

                              <StructuredListWrapper isCondensed>
                                <StructuredListHead>
                                  <StructuredListRow head>
                                    <StructuredListCell head>
                                      {t('settingsResRequesterCol')}
                                    </StructuredListCell>
                                    <StructuredListCell head>
                                      {tc('statusActive')}
                                    </StructuredListCell>
                                    <StructuredListCell head>
                                      {t('settingsResPolicyLabel')}
                                    </StructuredListCell>
                                  </StructuredListRow>
                                </StructuredListHead>
                                <StructuredListBody>
                                  {groupShares.map((share) => {
                                    const expired = isShareExpired(share);
                                    const count = share.requestCount ?? 0;
                                    const reqMeta = share.lastRequestedAt
                                      ? t('settingsResRequestsMeta', {
                                          count,
                                          time: formatLocalDateTime(
                                            share.lastRequestedAt,
                                          ),
                                        })
                                      : t('settingsResNeverRequested', {
                                          count,
                                        });
                                    const selectId = `share-policy-${encodeURIComponent(
                                      `${share.resourceAddress}-${share.granteeAddress}`,
                                    )}`;

                                    return (
                                      <StructuredListRow
                                        key={`${share.resourceAddress}:${share.granteeAddress}`}
                                      >
                                        <StructuredListCell>
                                          <div className="cb-profile-info">
                                            <span className="cb-inline-flex">
                                              <Avatar
                                                address={share.granteeAddress}
                                                size="sm"
                                              />
                                              <IdentityBadge
                                                address={share.granteeAddress}
                                                alwaysFull
                                              />
                                            </span>
                                            <span className="cb-text-helper">
                                              {reqMeta}
                                            </span>
                                          </div>
                                        </StructuredListCell>
                                        <StructuredListCell>
                                          {share.expiresAt ? (
                                            <IconIndicator
                                              kind={
                                                expired ? 'failed' : 'succeeded'
                                              }
                                              label={
                                                expired
                                                  ? t('settingsResExpiredBadge')
                                                  : t('settingsResExpiresAt', {
                                                      time: formatLocalDateTime(
                                                        share.expiresAt,
                                                      ),
                                                    })
                                              }
                                            />
                                          ) : (
                                            <IconIndicator
                                              kind="normal"
                                              label={policyLabel(share.policy)}
                                            />
                                          )}
                                        </StructuredListCell>
                                        <StructuredListCell>
                                          <Layer>
                                            <div className="cb-policy-select-wrap">
                                              <Select
                                                id={selectId}
                                                size="sm"
                                                hideLabel
                                                labelText={`${t('settingsResPolicyLabel')} · ${share.granteeAddress}`}
                                                value={share.policy}
                                                onChange={(e) =>
                                                  setResourceSharePolicy(
                                                    share.resourceAddress,
                                                    share.granteeAddress,
                                                    e.target
                                                      .value as ResourceSharePolicy,
                                                  )
                                                }
                                              >
                                                {SHARE_POLICIES.map((pol) => (
                                                  <SelectItem
                                                    key={pol}
                                                    value={pol}
                                                    text={policyLabel(pol)}
                                                  />
                                                ))}
                                              </Select>
                                            </div>
                                          </Layer>
                                        </StructuredListCell>
                                      </StructuredListRow>
                                    );
                                  })}
                                </StructuredListBody>
                              </StructuredListWrapper>
                            </Tile>
                          );
                        })}
                      </div>
                    ) : (
                      <Tile className="cb-empty-tile">
                        <NoDataEmptyState
                          size="sm"
                          illustrationTheme={illustrationTheme}
                          title={t('settingsResHeading')}
                          subtitle={t('settingsResEmpty')}
                        />
                      </Tile>
                    )}
                  </section>
                </Column>
              </Grid>
            </div>
          </TabPanel>

          {/* Tab 4: Approval History */}
          <TabPanel className="cb-settings-tab-panel">
            <div className="cb-settings-panel-stack">
              <Grid fullWidth className="cb-grid-default">
                <Column sm={4} md={8} lg={16}>
                  <section aria-labelledby="settings-approvals-heading">
                    <div className="cb-section-header">
                      <div>
                        <div className="cb-section-title-group">
                          <h2
                            id="settings-approvals-heading"
                            className="cb-section-title"
                          >
                            {t('settingsApprovalsHeading')}
                          </h2>
                          <Tag type="cool-gray" size="sm">
                            {sortedApprovals.length}
                          </Tag>
                        </div>
                        <p className="cb-section-subtitle">
                          {t('settingsApprovalsDesc')}
                        </p>
                      </div>

                      <div className="cb-section-actions">
                        <Button
                          kind="tertiary"
                          size="sm"
                          renderIcon={ArrowLeft}
                          onClick={() => openUserSettings('resources')}
                        >
                          {t('settingsBackToResourcesBtn').replace(/^←\s*/, '')}
                        </Button>
                      </div>
                    </div>

                    {sortedApprovals.length > 0 ? (
                      <div className="cb-table-wrap">
                        <StructuredListWrapper isCondensed>
                          <StructuredListHead>
                            <StructuredListRow head>
                              <StructuredListCell head>
                                {t('settingsTabApprovals')}
                              </StructuredListCell>
                              <StructuredListCell head>
                                {t('settingsResRequesterCol')}
                              </StructuredListCell>
                              <StructuredListCell head>
                                {t('sidebarThreads')}
                              </StructuredListCell>
                              <StructuredListCell head>
                                {t('settingsResPolicyLabel')}
                              </StructuredListCell>
                            </StructuredListRow>
                          </StructuredListHead>
                          <StructuredListBody>
                            {sortedApprovals.map((rec) => (
                              <StructuredListRow key={rec.id}>
                                <StructuredListCell>
                                  <div className="cb-profile-info">
                                    <IconIndicator
                                      kind={
                                        rec.decision === 'approved'
                                          ? 'succeeded'
                                          : 'failed'
                                      }
                                      label={
                                        rec.decision === 'approved'
                                          ? t('settingsApprovalApprovedBadge')
                                          : t('settingsApprovalRejectedBadge')
                                      }
                                    />
                                    <time className="cb-mono-meta">
                                      {formatLocalDateTime(rec.createdAt)}
                                    </time>
                                  </div>
                                </StructuredListCell>
                                <StructuredListCell>
                                  <div className="cb-profile-info">
                                    <span className="cb-inline-flex">
                                      <IdentityBadge
                                        address={rec.requesterAddress}
                                        alwaysFull
                                      />
                                      <span className="cb-text-helper">
                                        {t('inboxGateWantsToAccess')}
                                      </span>
                                      <IdentityBadge
                                        address={rec.resourceAddress}
                                        alwaysFull
                                      />
                                    </span>
                                    {rec.reason && (
                                      <span className="cb-text-helper">
                                        {prettifyPlainTextMentions(rec.reason, {
                                          mode: 'name-only',
                                        })}
                                      </span>
                                    )}
                                  </div>
                                </StructuredListCell>
                                <StructuredListCell>
                                  {rec.threadId ? (
                                    <Button
                                      kind="ghost"
                                      size="sm"
                                      onClick={() => openThread(rec.threadId!)}
                                    >
                                      #{rec.threadIid ?? '?'}
                                      {rec.threadTitle
                                        ? ` ${rec.threadTitle}`
                                        : ''}
                                    </Button>
                                  ) : (
                                    <span className="cb-text-helper">—</span>
                                  )}
                                </StructuredListCell>
                                <StructuredListCell>
                                  {rec.policyApplied ? (
                                    <span className="cb-text-secondary">
                                      {t('settingsApprovalPolicyMeta', {
                                        policy: policyLabel(rec.policyApplied),
                                      })}
                                    </span>
                                  ) : (
                                    <span className="cb-text-helper">—</span>
                                  )}
                                </StructuredListCell>
                              </StructuredListRow>
                            ))}
                          </StructuredListBody>
                        </StructuredListWrapper>
                      </div>
                    ) : (
                      <Tile className="cb-empty-tile">
                        <NoDataEmptyState
                          size="sm"
                          illustrationTheme={illustrationTheme}
                          title={t('settingsApprovalsHeading')}
                          subtitle={t('settingsApprovalsEmpty')}
                        />
                      </Tile>
                    )}
                  </section>
                </Column>
              </Grid>
            </div>
          </TabPanel>
        </TabPanels>
      </Tabs>

      {/* Add / Edit / Rotate Secret Modal */}
      <Modal
        open={secretModalOpen}
        modalHeading={
          editingSecret
            ? t('settingsSecretsModalEditTitle')
            : t('settingsSecretsModalAddTitle')
        }
        primaryButtonText={t('settingsSecretsModalSaveBtn')}
        secondaryButtonText={t('spawnAgentCancelBtn')}
        primaryButtonDisabled={formSubmitting}
        onRequestClose={() => {
          if (!formSubmitting) setSecretModalOpen(false);
        }}
        onRequestSubmit={() => {
          void handleSaveSecret();
        }}
      >
        <div className="cb-secret-modal-stack">
          {formError && (
            <InlineNotification
              kind="error"
              lowContrast
              title={t('settingsTabSecrets')}
              subtitle={formError}
              onCloseButtonClick={() => setFormError(null)}
            />
          )}

          <TextInput
            id="secret-form-name"
            labelText={t('settingsSecretsNameLabel')}
            placeholder={t('settingsSecretsNamePlaceholder')}
            helperText={t('settingsSecretsNameHint')}
            value={formName}
            onChange={(e) => setFormName(e.target.value)}
            data-modal-primary-focus
          />

          <TextInput
            id="secret-form-desc"
            labelText={t('settingsSecretsDescLabel')}
            placeholder={t('settingsSecretsDescPlaceholder')}
            value={formDesc}
            onChange={(e) => setFormDesc(e.target.value)}
          />

          {formValue.includes('\n') ? (
            <TextArea
              id="secret-form-value-multiline"
              labelText={
                editingSecret
                  ? t('settingsSecretsValueEditLabel')
                  : t('settingsSecretsValueLabel')
              }
              placeholder={t('settingsSecretsValuePlaceholder')}
              rows={4}
              value={formValue}
              onChange={(e) => setFormValue(e.target.value)}
            />
          ) : (
            <PasswordInput
              id="secret-form-value"
              labelText={
                editingSecret
                  ? t('settingsSecretsValueEditLabel')
                  : t('settingsSecretsValueLabel')
              }
              placeholder={t('settingsSecretsValuePlaceholder')}
              value={formValue}
              onChange={(e) => setFormValue(e.target.value)}
            />
          )}
        </div>
      </Modal>

      {/* Delete Secret Confirmation Modal */}
      <Modal
        open={Boolean(deletingSecret)}
        danger
        size="sm"
        modalHeading={t('settingsSecretsDeleteConfirmTitle')}
        primaryButtonText={t('settingsSecretsDeleteBtn')}
        secondaryButtonText={t('spawnAgentCancelBtn')}
        primaryButtonDisabled={deleteSubmitting}
        onRequestClose={() => {
          if (!deleteSubmitting) setDeletingSecret(null);
        }}
        onRequestSubmit={() => {
          void handleConfirmDeleteSecret();
        }}
      >
        <p className="cb-text-secondary">
          {deletingSecret
            ? t('settingsSecretsDeleteConfirmBody', { name: deletingSecret.name })
            : ''}
        </p>
      </Modal>
    </div>
  );
}

interface FragmentRowProps {
  sec: UserSecret;
  isExpanded: boolean;
  expandRowId: string;
  detail: SecretAccessDetail | undefined;
  isLoadingDetail: boolean;
  leaseStatusTag: (lease: SecretLease) => React.JSX.Element;
  onToggleExpand: () => void;
  onEdit: () => void;
  onDelete: () => void;
  onRevokeLease: (leaseId: string) => void;
}

function FragmentRow({
  sec,
  isExpanded,
  expandRowId,
  detail,
  isLoadingDetail,
  leaseStatusTag,
  onToggleExpand,
  onEdit,
  onDelete,
  onRevokeLease,
}: FragmentRowProps) {
  const t = useSliceT(SHELL_MESSAGES);
  return (
    <>
      <TableExpandRow
        aria-label={t('settingsSecretsExpandAria', { name: sec.name })}
        aria-controls={expandRowId}
        expandHeader="secret-expand-header"
        expandIconDescription={t('settingsSecretsExpandAria', { name: sec.name })}
        isExpanded={isExpanded}
        onExpand={onToggleExpand}
      >
        <TableCell>
          <span className="cb-secret-name-cell">
            <span className="cb-secret-key-chip">
              <Locked size={14} aria-hidden="true" />
              <span>${sec.name}</span>
            </span>
            {sec.needsUpdate && (
              <Tag type="red" size="sm">
                {t('settingsSecretsNeedsUpdateTag')}
              </Tag>
            )}
          </span>
        </TableCell>
        <TableCell>
          {sec.description ? (
            <span className="cb-text-secondary">{sec.description}</span>
          ) : (
            <span className="cb-text-helper">—</span>
          )}
        </TableCell>
        <TableCell>
          <Tag
            type={sec.activeLeaseCount > 0 ? 'green' : 'cool-gray'}
            size="sm"
          >
            {sec.activeLeaseCount} / {sec.totalLeaseCount}
          </Tag>
        </TableCell>
        <TableCell>
          <span className="cb-mono-meta">{sec.totalAccessCount}</span>
        </TableCell>
        <TableCell>
          {sec.lastAccessedAt ? (
            <time className="cb-mono-meta">
              {formatLocalDateTime(sec.lastAccessedAt)}
            </time>
          ) : (
            <span className="cb-text-helper">
              {t('settingsSecretsNeverAccessed')}
            </span>
          )}
        </TableCell>
        <TableCell>
          <time className="cb-mono-meta">
            {formatLocalDateTime(sec.updatedAt)}
          </time>
        </TableCell>
        <TableCell>
          <div className="cb-secret-row-actions">
            <Button
              kind="ghost"
              size="sm"
              hasIconOnly
              renderIcon={Edit}
              iconDescription={t('settingsSecretsEditBtn')}
              onClick={onEdit}
            />
            <Button
              kind="danger--ghost"
              size="sm"
              hasIconOnly
              renderIcon={TrashCan}
              iconDescription={t('settingsSecretsDeleteBtn')}
              onClick={onDelete}
            />
          </div>
        </TableCell>
      </TableExpandRow>

      {isExpanded && (
        <TableExpandedRow id={expandRowId} colSpan={8}>
          <div className="cb-secret-expanded-pane" data-testid={`secret-detail-${sec.name}`}>
            {isLoadingDetail && !detail ? (
              <p className="cb-text-helper">{t('settingsSecretsAuditLoading')}</p>
            ) : (
              <>
                <div className="cb-secret-audit-section">
                  <h4 className="cb-secret-audit-heading">
                    {t('settingsSecretsLeasesTitle', {
                      count: detail?.leases.length ?? 0,
                    })}
                  </h4>
                  {detail && detail.leases.length > 0 ? (
                    <div className="cb-secret-audit-table-wrap">
                      <Table size="sm" aria-label={t('settingsSecretsColLeases')}>
                        <TableHead>
                          <TableRow>
                            <TableHeader>{t('settingsSecretsLeaseColStatus')}</TableHeader>
                            <TableHeader>{t('settingsSecretsLeaseColUsage')}</TableHeader>
                            <TableHeader>{t('settingsSecretsLeaseColTtl')}</TableHeader>
                            <TableHeader>{t('settingsSecretsLeaseColExpires')}</TableHeader>
                            <TableHeader>{t('settingsSecretsLeaseColCreated')}</TableHeader>
                            <TableHeader>{t('settingsSecretsLeaseColAction')}</TableHeader>
                          </TableRow>
                        </TableHead>
                        <TableBody>
                          {detail.leases.map((lease) => (
                            <TableRow key={lease.id}>
                              <TableCell>{leaseStatusTag(lease)}</TableCell>
                              <TableCell>
                                <span className="cb-mono-meta">
                                  {lease.usedCount} / {lease.maxUses}
                                </span>
                              </TableCell>
                              <TableCell>
                                <span className="cb-mono-meta">
                                  {lease.ttlSpec || '—'}
                                </span>
                              </TableCell>
                              <TableCell>
                                <time className="cb-mono-meta">
                                  {formatLocalDateTime(lease.expiresAt)}
                                </time>
                              </TableCell>
                              <TableCell>
                                <time className="cb-mono-meta">
                                  {formatLocalDateTime(lease.createdAt)}
                                </time>
                              </TableCell>
                              <TableCell>
                                {lease.status === 'active' ? (
                                  <Button
                                    kind="danger--ghost"
                                    size="sm"
                                    renderIcon={StopOutline}
                                    onClick={() => onRevokeLease(lease.id)}
                                  >
                                    {t('settingsSecretsLeaseRevokeBtn')}
                                  </Button>
                                ) : (
                                  <span className="cb-text-helper">—</span>
                                )}
                              </TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    </div>
                  ) : (
                    <p className="cb-text-helper">{t('settingsSecretsLeasesEmpty')}</p>
                  )}
                </div>

                <div className="cb-secret-audit-section">
                  <h4 className="cb-secret-audit-heading">
                    {t('settingsSecretsAccessTitle', {
                      count: detail?.accesses.length ?? 0,
                    })}
                  </h4>
                  {detail && detail.accesses.length > 0 ? (
                    <div className="cb-secret-audit-table-wrap">
                      <Table size="sm" aria-label={t('settingsSecretsColAccesses')}>
                        <TableHead>
                          <TableRow>
                            <TableHeader>{t('settingsSecretsAccessColTime')}</TableHeader>
                            <TableHeader>{t('settingsSecretsAccessColAgent')}</TableHeader>
                            <TableHeader>{t('settingsSecretsAccessColWorker')}</TableHeader>
                            <TableHeader>{t('settingsSecretsAccessColHarness')}</TableHeader>
                            <TableHeader>{t('settingsSecretsAccessColIp')}</TableHeader>
                            <TableHeader>{t('settingsSecretsAccessColTurn')}</TableHeader>
                            <TableHeader>{t('settingsSecretsAccessColQuota')}</TableHeader>
                          </TableRow>
                        </TableHead>
                        <TableBody>
                          {detail.accesses.map((acc) => (
                            <TableRow key={acc.id}>
                              <TableCell>
                                <time className="cb-mono-meta">
                                  {formatLocalDateTime(acc.accessedAt)}
                                </time>
                              </TableCell>
                              <TableCell>
                                <IdentityBadge address={acc.agentAddress} alwaysFull />
                              </TableCell>
                              <TableCell>
                                <span className="cb-mono-meta">{acc.workerId}</span>
                              </TableCell>
                              <TableCell>
                                <Tag type="cyan" size="sm">
                                  {acc.harness}
                                </Tag>
                              </TableCell>
                              <TableCell>
                                <span className="cb-mono-meta">{acc.sourceIp}</span>
                              </TableCell>
                              <TableCell>
                                <span className="cb-mono-meta">
                                  {acc.turnId.slice(0, 8)}
                                  {acc.userAgent ? ` · ${acc.userAgent}` : ''}
                                </span>
                              </TableCell>
                              <TableCell>
                                <span className="cb-mono-meta">
                                  {acc.leaseUsedCount} / {acc.leaseMaxUses}
                                </span>
                              </TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    </div>
                  ) : (
                    <p className="cb-text-helper">{t('settingsSecretsAccessEmpty')}</p>
                  )}
                </div>
              </>
            )}
          </div>
        </TableExpandedRow>
      )}
    </>
  );
}
