import {
  Button,
  Column,
  Grid,
  Layer,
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
  Tabs,
  Tag,
  Tile,
  TileGroup,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import {
  Add,
  Archive,
  ArrowLeft,
  Moon,
  RecentlyViewed,
  Sun,
  Translate,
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
import type { ResourceShare, ResourceSharePolicy } from '../../types/models';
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

const SETTINGS_SECTIONS = ['general', 'resources', 'resources-history'] as const;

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
    openDashboard,
    openUserSettings,
    openThread,
    spawnAndOpenAgentProfile,
    archiveAgent,
    setResourceSharePolicy,
  } = useStudio();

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
    <div className="gl-dashboard">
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
          <TabPanel>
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

              {/* Logical Group 2: Theme & Language RadioTile Groups */}
              <Grid fullWidth narrow className="cb-grid-narrow">
                <Column sm={4} md={8} lg={8}>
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

                <Column sm={4} md={8} lg={8}>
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

          {/* Tab 2: Resource Consumer Access Control */}
          <TabPanel>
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

          {/* Tab 3: Approval History */}
          <TabPanel>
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
    </div>
  );
}
