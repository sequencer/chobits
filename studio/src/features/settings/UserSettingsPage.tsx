import {
  Archive,
  Check,
  History,
  Languages,
  Moon,
  Plus,
  ShieldCheck,
  Terminal,
  SlidersHorizontal,
  Sun,
} from 'lucide-react';
import { AgentHarnessSettings } from './AgentHarnessSettings';
import { useStudio } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import {
  formatVisibleName,
  prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import type { ResourceShare, ResourceSharePolicy } from '../../types/models';

const SHARE_POLICIES: ResourceSharePolicy[] = [
  'always_ask',
  '1d',
  '1w',
  '1m',
  '3m',
  '1y',
  'permanent',
];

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
  const { locale, setLocale } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const tp = useSliceT(PANEL_MESSAGES);
  const {
    centerView,
    settingsSection,
    isSiteAdmin,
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

  // Resource control groups only requesters who have already requested (or share records)
  // for resources granted by / owned by the signed-in viewer.
  const myShares = resourceShares.filter((s) => sameAddr(s.grantorAddress, viewer));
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

  return (
    <main className="gl-dashboard">
      <div className="gl-dash-container">
        <div className="gl-dash-head">
          <div>
            <button
              type="button"
              className="btn-subtle"
              onClick={openDashboard}
              style={{ marginLeft: -8, marginBottom: 4 }}
            >
              {t('settingsBackToDashboard')}
            </button>
            <h1>{t('settingsTitle')}</h1>
            <div style={{ fontSize: 13, color: 'var(--text-muted)', marginTop: 2 }}>
              {t('settingsSubtitlePrefix')} <IdentityBadge address={viewer} alwaysFull />
            </div>
          </div>
        </div>

        <nav className="gl-settings-tabs" role="tablist" aria-label={t('settingsTitle')}>
          <button
            type="button"
            role="tab"
            aria-selected={settingsSection === 'general'}
            className={`gl-settings-tab${settingsSection === 'general' ? ' active' : ''}`}
            onClick={() => openUserSettings('general')}
          >
            <SlidersHorizontal size={14} aria-hidden="true" />
            <span>{t('settingsTabGeneral')}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={settingsSection === 'resources' || settingsSection === 'resources-history'}
            className={`gl-settings-tab${
              settingsSection === 'resources' || settingsSection === 'resources-history'
                ? ' active'
                : ''
            }`}
            onClick={() => openUserSettings('resources')}
          >
            <ShieldCheck size={14} aria-hidden="true" />
            <span>{t('settingsTabResources')}</span>
            {myShares.length > 0 && <span className="gl-badge">{myShares.length}</span>}
          </button>
          <button
              type="button"
              role="tab"
              aria-selected={settingsSection === 'harnesses'}
              className={settingsSection === 'harnesses' ? 'gl-settings-tab active' : 'gl-settings-tab'}
              onClick={() => openUserSettings('harnesses')}
            >
              <Terminal size={14} aria-hidden="true" />
            {locale === 'zh-CN' ? '运行器' : 'Harnesses'}
          </button>
        </nav>

        {settingsSection === 'harnesses' && (
          <AgentHarnessSettings key={viewer} agents={identities.filter((agent) => {
            if (agent.kind !== 'agent' || agent.archived || !agent.workerAddress) return false;
            return (isSiteAdmin && agent.site === siteId) || sameAddr(agent.creator, viewer) ||
              workerResources.some(w => sameAddr(w.address, agent.workerAddress) && w.owners.some(o => sameAddr(o, viewer)));
          })} />
        )}

        {settingsSection === 'general' && (
          <>
            {/* Signed-in identity overview */}
            <section className="gl-dash-section">
              <div className="gl-dash-section-head">
                <div className="gl-dash-section-title">
                  <span>{t('settingsProfileSection')}</span>
                </div>
              </div>
              <div
                style={{
                  padding: 16,
                  display: 'flex',
                  alignItems: 'center',
                  gap: 14,
                  flexWrap: 'wrap',
                }}
              >
                <Avatar address={viewer} size="xl" />
                <div style={{ display: 'flex', flexDirection: 'column', gap: 4, minWidth: 0, flex: 1 }}>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                    <strong style={{ fontSize: 16 }}>
                      {info?.displayName ?? formatVisibleName(viewer)}
                    </strong>
                    <IdentityBadge address={viewer} alwaysFull />
                  </div>
                  {viewerParsed.uuid ? (
                    <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                      ~{viewerParsed.uuid}
                    </div>
                  ) : null}
                  <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
                    {t('settingsRoleLabel')}: {info?.role ?? 'Collaborator'}
                    {siteInfo ? (
                      <>
                        {' · '}
                        {t('settingsHomeSite')}: {siteInfo.label}{' '}
                        <span className="mono" style={{ color: 'var(--text-muted)' }}>
                          ({siteInfo.id})
                        </span>
                      </>
                    ) : null}
                  </div>
                </div>
              </div>
            </section>

            {/* Appearance & Theme settings */}
            <section className="gl-dash-section">
              <div className="gl-dash-section-head">
                <div className="gl-dash-section-title">
                  <span>{t('settingsAppearanceSection')}</span>
                </div>
                <span style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                  {t('settingsThemeDesc')}
                </span>
              </div>
              <div style={{ padding: 16 }}>
                <div
                  className="gl-settings-grid"
                  role="radiogroup"
                  aria-label={t('settingsAppearanceSection')}
                >
                  <button
                    type="button"
                    role="radio"
                    aria-checked={theme === 'light'}
                    className={`gl-settings-option ${theme === 'light' ? 'active' : ''}`}
                    onClick={() => setTheme('light')}
                  >
                    <div className="gl-settings-option-head">
                      <span
                        style={{ display: 'inline-flex', alignItems: 'center', gap: 7, fontWeight: 600 }}
                      >
                        <Sun size={15} />
                        <span>{t('settingsThemeLightTitle')}</span>
                      </span>
                      {theme === 'light' && (
                        <span className="gl-badge blue">
                          <Check size={12} />
                          <span>{t('settingsActiveBadge')}</span>
                        </span>
                      )}
                    </div>
                    <span className="gl-settings-option-desc">{t('settingsThemeLightDesc')}</span>
                  </button>

                  <button
                    type="button"
                    role="radio"
                    aria-checked={theme === 'dark'}
                    className={`gl-settings-option ${theme === 'dark' ? 'active' : ''}`}
                    onClick={() => setTheme('dark')}
                  >
                    <div className="gl-settings-option-head">
                      <span
                        style={{ display: 'inline-flex', alignItems: 'center', gap: 7, fontWeight: 600 }}
                      >
                        <Moon size={15} />
                        <span>{t('settingsThemeDarkTitle')}</span>
                      </span>
                      {theme === 'dark' && (
                        <span className="gl-badge blue">
                          <Check size={12} />
                          <span>{t('settingsActiveBadge')}</span>
                        </span>
                      )}
                    </div>
                    <span className="gl-settings-option-desc">{t('settingsThemeDarkDesc')}</span>
                  </button>
                </div>
              </div>
            </section>

            {/* i18n Language settings */}
            <section className="gl-dash-section">
              <div className="gl-dash-section-head">
                <div className="gl-dash-section-title">
                  <span>{t('settingsLanguageSection')}</span>
                </div>
                <span style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                  {t('settingsLanguageDesc')}
                </span>
              </div>
              <div style={{ padding: 16 }}>
                <div
                  className="gl-settings-grid"
                  role="radiogroup"
                  aria-label={t('settingsLanguageSection')}
                >
                  <button
                    type="button"
                    role="radio"
                    aria-checked={locale === 'zh-CN'}
                    className={`gl-settings-option ${locale === 'zh-CN' ? 'active' : ''}`}
                    onClick={() => setLocale('zh-CN')}
                  >
                    <div className="gl-settings-option-head">
                      <span
                        style={{ display: 'inline-flex', alignItems: 'center', gap: 7, fontWeight: 600 }}
                      >
                        <Languages size={15} />
                        <span>{t('settingsLangZhTitle')}</span>
                      </span>
                      {locale === 'zh-CN' && (
                        <span className="gl-badge blue">
                          <Check size={12} />
                          <span>{t('settingsActiveBadge')}</span>
                        </span>
                      )}
                    </div>
                    <span className="gl-settings-option-desc">{t('settingsLangZhDesc')}</span>
                  </button>

                  <button
                    type="button"
                    role="radio"
                    aria-checked={locale === 'en'}
                    className={`gl-settings-option ${locale === 'en' ? 'active' : ''}`}
                    onClick={() => setLocale('en')}
                  >
                    <div className="gl-settings-option-head">
                      <span
                        style={{ display: 'inline-flex', alignItems: 'center', gap: 7, fontWeight: 600 }}
                      >
                        <Languages size={15} />
                        <span>{t('settingsLangEnTitle')}</span>
                      </span>
                      {locale === 'en' && (
                        <span className="gl-badge blue">
                          <Check size={12} />
                          <span>{t('settingsActiveBadge')}</span>
                        </span>
                      )}
                    </div>
                    <span className="gl-settings-option-desc">{t('settingsLangEnDesc')}</span>
                  </button>
                </div>
              </div>
            </section>

            {/* Spawned agent mailboxes & archival */}
            <section className="gl-dash-section">
              <div className="gl-dash-section-head">
                <div className="gl-dash-section-title">
                  <span>{t('settingsSpawnedAgentsHeading')}</span>
                  <span className="gl-badge">{myAgents.length}</span>
                </div>
                <button
                  type="button"
                  className="btn-sm btn-confirm"
                  onClick={(e) => {
                    void spawnAndOpenAgentProfile(e.currentTarget);
                  }}
                >
                  <Plus size={12} aria-hidden="true" />
                  <span>{t('settingsSpawnAgentBtn').replace(/^\+\s*/, '')}</span>
                </button>
              </div>
              <div className="gl-settings-section-sub">{t('settingsSpawnedAgentsDesc')}</div>

              {myAgents.length > 0 ? (
                myAgents.map((agent) => {
                  const isArchived = Boolean(agent.archived || agent.status === 'archived');
                  return (
                    <div key={agent.address} className="gl-dash-row">
                      <div className="gl-dash-row-main">
                        <div className="gl-dash-row-content">
                          <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                            <Avatar address={agent.address} size="sm" />
                            <IdentityBadge address={agent.address} alwaysFull />
                            <span className="mono" style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                              {agent.harness ?? 'agent'} · {agent.model ?? '-'}
                            </span>
                            {agent.originThreadId && (
                              <button
                                type="button"
                                className="gl-id-thread-chip"
                                onClick={() => openThread(agent.originThreadId!)}
                              >
                                <span className="mono">#{agent.originThreadIid ?? '?'}</span>
                                {agent.originThreadTitle ? ` ${agent.originThreadTitle}` : ''}
                              </button>
                            )}
                          </div>
                        </div>
                      </div>
                      <div className="gl-dash-actions">
                        {isArchived ? (
                          <span className="gl-badge err">{tp('archivedBadge')}</span>
                        ) : (
                          <button
                            type="button"
                            className="btn-sm btn-danger-subtle"
                            onClick={() => archiveAgent(agent.address)}
                          >
                            <Archive size={12} aria-hidden="true" />
                            <span>{tp('archiveAgentBtn')}</span>
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })
              ) : (
                <div className="gl-dash-empty">{t('settingsNoSpawnedAgents')}</div>
              )}
            </section>
          </>
        )}

        {settingsSection === 'resources' && (
          <section className="gl-dash-section">
            <div className="gl-dash-section-head">
              <div className="gl-dash-section-title">
                <span>{t('settingsResHeading')}</span>
                <span className="gl-badge">{myShares.length}</span>
              </div>
              <button
                type="button"
                className="btn-sm"
                onClick={() => openUserSettings('resources-history')}
              >
                <History size={13} aria-hidden="true" />
                <span>{t('settingsOpenHistoryBtn', { count: sortedApprovals.length })}</span>
              </button>
            </div>
            <div className="gl-settings-section-sub">{t('settingsResDesc')}</div>

            {resourceGroups.length > 0 ? (
              resourceGroups.map(([resourceAddr, groupShares]) => {
                const resIdentity = getIdentity(resourceAddr);
                const workerMeta = workerResources.find((w) =>
                  sameAddr(w.address, resourceAddr),
                );
                return (
                  <div key={resourceAddr} className="gl-res-group">
                    <div className="gl-res-group-head">
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                        {resIdentity ? (
                          <IdentityBadge address={resourceAddr} alwaysFull />
                        ) : (
                          <strong className="mono" style={{ fontSize: 13 }}>
                            {workerMeta ? `${workerMeta.name} (${workerMeta.harness}@${workerMeta.site})` : resourceAddr}
                          </strong>
                        )}
                        {resIdentity?.harness && (
                          <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                            {resIdentity.harness}
                            {resIdentity.model ? ` · ${resIdentity.model}` : ''}
                          </span>
                        )}
                      </div>
                      <span className="gl-badge blue">{t('settingsResOwnerNote')}</span>
                    </div>

                    {groupShares.map((share) => {
                      const expired = isShareExpired(share);
                      const count = share.requestCount ?? 0;
                      const reqMeta = share.lastRequestedAt
                        ? t('settingsResRequestsMeta', {
                            count,
                            time: formatLocalDateTime(share.lastRequestedAt),
                          })
                        : t('settingsResNeverRequested', { count });

                      return (
                        <div key={`${share.resourceAddress}:${share.granteeAddress}`} className="gl-dash-row">
                          <div className="gl-dash-row-main">
                            <div className="gl-dash-row-content">
                              <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                                <Avatar address={share.granteeAddress} size="sm" />
                                <IdentityBadge address={share.granteeAddress} alwaysFull />
                                {share.expiresAt && (
                                  <span
                                    className={`gl-badge ${expired ? 'err' : 'open'}`}
                                    style={{ fontSize: 11 }}
                                  >
                                    {expired
                                      ? t('settingsResExpiredBadge')
                                      : t('settingsResExpiresAt', {
                                          time: formatLocalDateTime(share.expiresAt),
                                        })}
                                  </span>
                                )}
                              </div>
                              <div style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                                {reqMeta}
                              </div>
                            </div>
                          </div>

                          <div className="gl-dash-actions">
                            <select
                              className="gl-res-policy-select"
                              aria-label={`${t('settingsResPolicyLabel')} · ${share.granteeAddress}`}
                              value={share.policy}
                              onChange={(e) =>
                                setResourceSharePolicy(
                                  share.resourceAddress,
                                  share.granteeAddress,
                                  e.target.value as ResourceSharePolicy,
                                )
                              }
                            >
                              {SHARE_POLICIES.map((pol) => (
                                <option key={pol} value={pol}>
                                  {policyLabel(pol)}
                                </option>
                              ))}
                            </select>
                          </div>
                        </div>
                      );
                    })}
                  </div>
                );
              })
            ) : (
              <div className="gl-dash-empty">{t('settingsResEmpty')}</div>
            )}
          </section>
        )}

        {settingsSection === 'resources-history' && (
          <section className="gl-dash-section">
            <div className="gl-dash-section-head">
              <div className="gl-dash-section-title">
                <span>{t('settingsApprovalsHeading')}</span>
                <span className="gl-badge">{sortedApprovals.length}</span>
              </div>
              <button
                type="button"
                className="btn-sm"
                onClick={() => openUserSettings('resources')}
              >
                {t('settingsBackToResourcesBtn')}
              </button>
            </div>
            <div className="gl-settings-section-sub">{t('settingsApprovalsDesc')}</div>

            {sortedApprovals.length > 0 ? (
              sortedApprovals.map((rec) => (
                <div key={rec.id} className="gl-dash-row">
                  <div className="gl-dash-row-main">
                    <div className="gl-dash-row-content">
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                        <span
                          className={`gl-badge ${rec.decision === 'approved' ? 'open' : 'err'}`}
                        >
                          {rec.decision === 'approved'
                            ? t('settingsApprovalApprovedBadge')
                            : t('settingsApprovalRejectedBadge')}
                        </span>
                        <IdentityBadge address={rec.requesterAddress} alwaysFull />
                        <span className="gl-gate-silent-verb">{t('inboxGateWantsToAccess')}</span>
                        <IdentityBadge address={rec.resourceAddress} alwaysFull />
                        {rec.threadId && (
                          <button
                            type="button"
                            className="gl-id-thread-chip"
                            onClick={() => openThread(rec.threadId!)}
                          >
                            <span className="mono">#{rec.threadIid ?? '?'}</span>
                            {rec.threadTitle ? ` ${rec.threadTitle}` : ''}
                          </button>
                        )}
                      </div>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap', fontSize: 12, color: 'var(--text-muted)' }}>
                        <time className="mono">{formatLocalDateTime(rec.createdAt)}</time>
                        {rec.policyApplied && (
                          <span>
                            {t('settingsApprovalPolicyMeta', {
                              policy: policyLabel(rec.policyApplied),
                            })}
                          </span>
                        )}
                        {rec.reason && (
                          <span>
                            {prettifyPlainTextMentions(rec.reason, { mode: 'name-only' })}
                          </span>
                        )}
                      </div>
                    </div>
                  </div>
                </div>
              ))
            ) : (
              <div className="gl-dash-empty">{t('settingsApprovalsEmpty')}</div>
            )}
          </section>
        )}
      </div>
    </main>
  );
}
