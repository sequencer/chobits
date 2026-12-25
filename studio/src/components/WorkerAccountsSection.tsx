import { memo, useMemo, useState } from 'react';
import type { FormEvent, JSX } from 'react';
import {
  Button, Checkbox, DismissibleTag, InlineLoading, InlineNotification, Layer, Select, SelectItem,
  TextInput, Tile, preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastTag as Tag } from './FastCarbon';
import { Login, Logout, Renew, Send, Share } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../api/studioContext';
import { parseIdentityAddress } from '../api/wakePlan';
import { formatVisibleAddress } from '../lib/identityPrettifier';
import { formatLocalDateTime } from '../lib/localTime';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useI18n, useSliceT } from '../i18n/index';
import type { SlotExternalPolicy, SlotHealth, SlotLocalPolicy, WorkerAccountSlot } from '../types/models';
import { CarbonQuotaMeter } from './CarbonCharts';
import { IdentityBadge } from './IdentityBadge';
import '../features/modals/modals.scss';
import '../styles/carbon-form-controls.scss';
import '../styles/carbon-tooltip.scss';

export interface OpenWorkerLoginRequest {
  workerAddress: string;
  harness: string;
  label?: string;
  reloginSlotId?: string;
}

export interface WorkerAccountsSectionProps {
  query: string;
  onOpenLogin: (req: OpenWorkerLoginRequest) => void;
}

type IdMsgKey = keyof (typeof IDENTITY_MESSAGES)['en'];

const HEALTH_KEY: Record<SlotHealth, IdMsgKey> = {
  loading: 'workerAccountsHealthLoading',
  ready: 'workerAccountsHealthReady',
  unavailable: 'workerAccountsHealthUnavailable',
  exhausted: 'workerAccountsHealthExhausted',
  auth_expired: 'workerAccountsHealthAuthExpired',
  logged_out: 'workerAccountsHealthLoggedOut',
};

const POLICY_KEY: Record<SlotLocalPolicy, IdMsgKey> = {
  owner_only: 'workerAccountsPolicyOwnerOnly',
  allow_borrow: 'workerAccountsPolicyAllowBorrow',
  allow_team: 'workerAccountsPolicyAllowTeam',
  allow_global: 'workerAccountsPolicyAllowGlobal',
};

const healthToIndicatorKind = (health: SlotHealth): 'succeeded' | 'failed' | 'caution-minor' | 'in-progress' =>
  health === 'ready' ? 'succeeded' : health === 'loading' ? 'in-progress' : health === 'auth_expired' ? 'caution-minor' : 'failed';

const quotaMeterStatus = (pct: number, health: SlotHealth): 'success' | 'warning' | 'danger' =>
  health === 'logged_out' || health === 'exhausted' || health === 'unavailable' || pct < 15 ? 'danger' : health === 'auth_expired' || health === 'loading' || pct < 40 ? 'warning' : 'success';

const clampPct = (pct: number): number => (Number.isFinite(pct) ? Math.max(0, Math.min(100, Math.round(pct))) : 0);

export const WorkerAccountsSection = memo(function WorkerAccountsSection({ query, onOpenLogin }: WorkerAccountsSectionProps): JSX.Element {
  const { viewer, peeringEnabled, sites, identities, workerResources, workerAccounts, teams } = useStudioSelector(
    (s) => ({
      viewer: s.viewer, peeringEnabled: s.peeringEnabled, sites: s.sites, identities: s.identities,
      workerResources: s.workerResources, workerAccounts: s.workerAccounts, teams: s.teams,
    }),
    shallowEqual,
  );
  const { updateWorkerAccountSlot, logoutWorkerAccountSlot, probeWorkerAccountSlot, requestBorrowWorkerAccountSlot } = useStudioActions();
  const { tc } = useI18n();
  const t = useSliceT(IDENTITY_MESSAGES);

  const localSite = useMemo(() => {
    const parsed = parseIdentityAddress(viewer);
    return identities.find((id) => id.address === viewer || id.address === parsed.canonical)?.site || parsed.site || '';
  }, [identities, viewer]);

  const localWorkers = useMemo(() => (localSite ? workerResources.filter((w) => w.site === localSite) : workerResources), [localSite, workerResources]);

  const [selectedWorkerAddr, setSelectedWorkerAddr] = useState('');
  const [newLabel, setNewLabel] = useState('');
  const [borrowStateBySlot, setBorrowStateBySlot] = useState<Record<string, 'sending' | 'sent' | 'already_allowed' | string>>({});
  const [confirmLogoutSlotId, setConfirmLogoutSlotId] = useState<string | null>(null);
  const [delegationDraftBySlot, setDelegationDraftBySlot] = useState<Record<string, { peerSiteId: string; custodianAddress: string }>>({});
  const [slotErrorById, setSlotErrorById] = useState<Record<string, string>>({});
  const [probeNoticeById, setProbeNoticeById] = useState<Record<string, string>>({});

  const effectiveWorkerAddr = localWorkers.some((w) => w.address === selectedWorkerAddr) ? selectedWorkerAddr : (localWorkers[0]?.address ?? '');
  const localTeams = useMemo(() => (localSite ? teams.filter((tm) => tm.siteId === localSite) : teams), [localSite, teams]);
  const remotePeerSiteIds = useMemo(() => [...new Set(sites.map((s) => s.id).filter((id) => id && id !== localSite))].sort(), [localSite, sites]);

  const remoteHumansBySite = useMemo(() => {
    const map = new Map<string, typeof identities>();
    for (const id of identities) {
      if (id.kind !== 'human') continue;
      const site = id.site || parseIdentityAddress(id.address).site;
      if (!site || site === localSite) continue;
      const list = map.get(site) ?? [];
      list.push(id);
      map.set(site, list);
    }
    return map;
  }, [identities, localSite]);

  const normalizedQuery = query.trim().toLowerCase();
  const filteredSlots = useMemo(() => {
    if (!normalizedQuery) return workerAccounts;
    return workerAccounts.filter((slot) =>
      [slot.label, slot.harness, slot.workerAddress, slot.originSite, slot.ownerAddress, slot.custodianAddress ?? '', slot.health, slot.localPolicy, slot.externalPolicy, slot.quotaHint ?? '']
        .join(' ')
        .toLowerCase()
        .includes(normalizedQuery),
    );
  }, [normalizedQuery, workerAccounts]);

  const runSlotAction = async (slotId: string, fn: () => Promise<{ error?: string }>): Promise<boolean> => {
    setSlotErrorById((prev) => ({ ...prev, [slotId]: '' }));
    const res = await fn();
    if (res.error) {
      setSlotErrorById((prev) => ({ ...prev, [slotId]: res.error! }));
      return false;
    }
    return true;
  };

  const handleLoginSubmit = (e: FormEvent<HTMLFormElement>): void => {
    e.preventDefault();
    const worker = localWorkers.find((w) => w.address === effectiveWorkerAddr);
    if (!worker) return;
    onOpenLogin({ workerAddress: worker.address, harness: worker.harness, label: newLabel.trim() || undefined });
    setNewLabel('');
  };

  const handleAddDelegation = async (slot: WorkerAccountSlot) => {
    const draft = delegationDraftBySlot[slot.id];
    const peerSiteId = (draft?.peerSiteId ?? remotePeerSiteIds[0] ?? '').trim();
    const custodianAddress = (draft?.custodianAddress || (remoteHumansBySite.get(peerSiteId) ?? [])[0]?.address || '').trim();
    if (!peerSiteId || !custodianAddress) return;
    const nextDelegations = [...slot.delegations.filter((d) => d.peerSiteId !== peerSiteId), { peerSiteId, custodianAddress }];
    if (await runSlotAction(slot.id, () => updateWorkerAccountSlot(slot.id, { externalPolicy: 'share_control', delegations: nextDelegations }))) {
      setDelegationDraftBySlot((prev) => ({ ...prev, [slot.id]: { peerSiteId, custodianAddress: '' } }));
    }
  };

  const handleBorrow = async (slot: WorkerAccountSlot) => {
    setBorrowStateBySlot((prev) => ({ ...prev, [slot.id]: 'sending' }));
    const res = await requestBorrowWorkerAccountSlot(slot.id);
    const next = res.error ? res.error : res.result?.status === 'already_allowed' ? 'already_allowed' : 'sent';
    setBorrowStateBySlot((prev) => ({ ...prev, [slot.id]: next }));
  };

  const canShowFederationControls = peeringEnabled || remotePeerSiteIds.length > 0;

  return (
    <section className="cb-wa-section" data-testid="worker-accounts-section">
      <div className="cb-dir-section-head">
        <h3 className="cb-dir-section-title">{t('workerAccountsHeading')}</h3>
        <Tag size="sm" type="cool-gray">{filteredSlots.length}</Tag>
      </div>

      {localWorkers.length > 0 ? (
        <Layer>
          <form onSubmit={handleLoginSubmit} className="cb-wa-toolbar">
            <div className="cb-dir-inline-field">
              <Select id="cb-wa-login-worker" size="sm" hideLabel labelText={t('workerAccountsWorkerAria')} value={effectiveWorkerAddr} onChange={(e) => setSelectedWorkerAddr(e.target.value)}>
                {localWorkers.map((w) => <SelectItem key={w.address} value={w.address} text={`${w.name} (${w.harness}@${w.site})`} />)}
              </Select>
            </div>
            <div className="cb-dir-inline-field-wide">
              <TextInput id="cb-wa-login-label" size="sm" hideLabel labelText={t('workerAccountsLabelAria')} placeholder={t('workerAccountsLabelPlaceholder')} value={newLabel} onChange={(e) => setNewLabel(e.target.value)} />
            </div>
            <Button type="submit" kind="primary" size="sm" renderIcon={Login} disabled={!effectiveWorkerAddr} data-testid="login-account-btn">
              {t('workerAccountsLoginBtn').replace(/^\+\s*/, '')}
            </Button>
          </form>
        </Layer>
      ) : (
        <InlineNotification kind="info" lowContrast hideCloseButton title={t('workerAccountsNoLocalWorkers')} />
      )}

      {filteredSlots.length > 0 ? (
        <ul className="cb-dir-grid">
          {filteredSlots.map((slot) => {
            const pct = clampPct(slot.remainingPct);
            const isDelegated = Boolean(localSite && slot.originSite !== localSite);
            const isHomeSite = !localSite || slot.originSite === localSite;
            const borrowState = borrowStateBySlot[slot.id];
            const draft = delegationDraftBySlot[slot.id] ?? { peerSiteId: remotePeerSiteIds[0] ?? '', custodianAddress: '' };
            const draftRemoteHumans = remoteHumansBySite.get(draft.peerSiteId) ?? [];

            return (
              <li key={slot.id} className="cb-dir-grid-item">
                <Tile className="cb-dir-card" data-testid={`worker-account-card-${slot.id}`}>
                  <div className="cb-dir-card-head">
                    <div className="cb-dir-card-identity-meta">
                      <div className="cb-dir-tag-row">
                        <h4 className="cb-dir-card-title">{slot.label}</h4>
                        <Tag size="sm" type="purple">{slot.harness}</Tag>
                        {isDelegated && <Tag size="sm" type="blue">{t('workerAccountsDelegatedBadge')}</Tag>}
                      </div>
                      <div className="cb-modal-mono cb-modal-helper">{slot.workerAddress}</div>
                    </div>
                    <IconIndicator kind={healthToIndicatorKind(slot.health)} label={t(HEALTH_KEY[slot.health])} />
                  </div>

                  {slot.health === 'exhausted' && slot.resetAt && (
                    <div className="cb-wa-reset-note">{t('workerAccountsResetAt', { time: formatLocalDateTime(slot.resetAt) })}</div>
                  )}

                  {slot.health === 'loading' ? (
                    <div className="cb-wa-quota-block" data-testid={`worker-account-loading-${slot.id}`}>
                      <InlineLoading description={slot.quotaHint || t('workerAccountsLoadingQuota')} />
                    </div>
                  ) : (
                    <div className="cb-wa-quota-block">
                      <div className="cb-wa-quota-head">
                        <span className="cb-wa-quota-pct">{t('workerAccountsRemainingPct', { pct })}</span>
                        <span className="cb-wa-quota-usage">{t('workerAccountsUsageMeta', { turns: slot.activeTurnCount ?? 0, agents: slot.boundAgentCount ?? 0 })}</span>
                      </div>
                      <CarbonQuotaMeter label={slot.label} percent={pct} status={quotaMeterStatus(pct, slot.health)} height="28px" />
                      {slot.health === 'unavailable' ? (
                        <InlineNotification
                          kind="error"
                          lowContrast
                          hideCloseButton
                          title={slot.quotaHint || t('workerAccountsHealthUnavailable')}
                          subtitle={t('workerAccountsUnavailableAdminHint')}
                        />
                      ) : (
                        slot.quotaHint && <div className="cb-modal-mono cb-modal-helper">{slot.quotaHint}</div>
                      )}
                    </div>
                  )}

                  <div className="cb-modal-stack-sm">
                    <div className="cb-wa-meta-row">
                      <span>{t('workerAccountsOwnerLabel')}:</span>
                      <IdentityBadge address={slot.ownerAddress} disablePopover />
                    </div>
                    {slot.custodianAddress && (
                      <div className="cb-wa-meta-row">
                        <span>{t('workerAccountsCustodianLabel')}:</span>
                        <IdentityBadge address={slot.custodianAddress} disablePopover />
                      </div>
                    )}
                  </div>

                  <div className="cb-dir-tag-row">
                    <Tag size="sm" type="cool-gray">{t(POLICY_KEY[slot.localPolicy])}</Tag>
                    {isHomeSite && (
                      <Tag size="sm" type="outline">
                        {slot.externalPolicy === 'share_control'
                          ? t('workerAccountsExternalSharedCount', { count: slot.delegations.length })
                          : t('workerAccountsExternalLocalOnly')}
                      </Tag>
                    )}
                  </div>

                  {slot.viewerAccess === 'borrowable' && slot.health !== 'logged_out' && (
                    <div className="cb-modal-stack-sm">
                      <Button kind="primary" size="sm" renderIcon={Send} disabled={borrowState === 'sending' || borrowState === 'sent'} data-testid={`request-borrow-btn-${slot.id}`} onClick={() => void handleBorrow(slot)}>
                        {borrowState === 'sending' ? t('workerAccountsBorrowSending') : t('workerAccountsRequestBorrowBtn')}
                      </Button>
                      {borrowState === 'sent' && <InlineNotification kind="success" lowContrast hideCloseButton title={t('workerAccountsBorrowSent')} />}
                      {borrowState === 'already_allowed' && <InlineNotification kind="success" lowContrast hideCloseButton title={t('workerAccountsBorrowAlreadyAllowed')} />}
                      {borrowState && borrowState !== 'sending' && borrowState !== 'sent' && borrowState !== 'already_allowed' && (
                        <InlineNotification kind="error" lowContrast hideCloseButton title={borrowState} />
                      )}
                    </div>
                  )}

                  {slot.canManagePolicy && (
                    <Layer withBackground className="cb-wa-controls">
                      <Select
                        id={`cb-wa-local-policy-${slot.id}`}
                        size="sm"
                        labelText={t('workerAccountsLocalPolicyLabel')}
                        data-testid={`slot-local-policy-${slot.id}`}
                        value={slot.localPolicy}
                        onChange={(e) => void runSlotAction(slot.id, () => updateWorkerAccountSlot(slot.id, { localPolicy: e.target.value as SlotLocalPolicy }))}
                      >
                        {(['owner_only', 'allow_borrow', 'allow_team', 'allow_global'] as const).map((p) => (
                          <SelectItem key={p} value={p} text={t(POLICY_KEY[p])} />
                        ))}
                      </Select>

                      {slot.localPolicy === 'allow_team' && (
                        <div className="cb-modal-stack-sm">
                          <span className="cb-wa-sublabel">{t('workerAccountsTeamsLabel')}</span>
                          {localTeams.length > 0 ? (
                            <div className="cb-wa-checkbox-list">
                              {localTeams.map((team) => {
                                const checked = slot.teamIds.includes(team.id);
                                return (
                                  <Checkbox
                                    key={team.id}
                                    id={`cb-wa-team-${slot.id}-${team.id}`}
                                    labelText={team.name}
                                    checked={checked}
                                    onChange={() => {
                                      const nextTeamIds = checked ? slot.teamIds.filter((id) => id !== team.id) : [...slot.teamIds, team.id];
                                      void runSlotAction(slot.id, () => updateWorkerAccountSlot(slot.id, { teamIds: nextTeamIds }));
                                    }}
                                  />
                                );
                              })}
                            </div>
                          ) : (
                            <div className="cb-modal-helper">{t('workerAccountsNoTeamsHint')}</div>
                          )}
                        </div>
                      )}

                      {isHomeSite && canShowFederationControls && (
                        <div className="cb-modal-stack-sm">
                          <Select
                            id={`cb-wa-ext-policy-${slot.id}`}
                            size="sm"
                            labelText={t('workerAccountsExternalPolicyLabel')}
                            data-testid={`slot-external-policy-${slot.id}`}
                            value={slot.externalPolicy}
                            onChange={(e) => {
                              const nextExternal = e.target.value as SlotExternalPolicy;
                              void runSlotAction(slot.id, () => updateWorkerAccountSlot(slot.id, { externalPolicy: nextExternal, ...(nextExternal === 'local_only' ? { delegations: [] } : {}) }));
                            }}
                          >
                            <SelectItem value="local_only" text={t('workerAccountsExternalLocalOnly')} />
                            <SelectItem value="share_control" text={t('workerAccountsExternalShareControl')} />
                          </Select>

                          {slot.externalPolicy === 'share_control' && (
                            <div className="cb-modal-stack-sm">
                              <span className="cb-wa-sublabel">{t('workerAccountsDelegationsLabel')}</span>
                              {slot.delegations.length > 0 && (
                                <div className="cb-dir-tag-row">
                                  {slot.delegations.map((del) => {
                                    const aria = t('workerAccountsRemoveDelegationAria', { site: del.peerSiteId });
                                    return (
                                      <DismissibleTag
                                        key={del.peerSiteId}
                                        size="sm"
                                        type="teal"
                                        text={`${del.peerSiteId} → @${formatVisibleAddress(del.custodianAddress)}`}
                                        title={aria}
                                        dismissTooltipLabel={aria}
                                        onClose={() => void runSlotAction(slot.id, () => updateWorkerAccountSlot(slot.id, { delegations: slot.delegations.filter((d) => d.peerSiteId !== del.peerSiteId) }))}
                                      />
                                    );
                                  })}
                                </div>
                              )}

                              <div className="cb-dir-inline-form">
                                <div className="cb-dir-inline-field">
                                  {remotePeerSiteIds.length > 0 ? (
                                    <Select
                                      id={`cb-wa-del-site-${slot.id}`}
                                      size="sm"
                                      hideLabel
                                      labelText={t('workerAccountsPeerSitePlaceholder')}
                                      value={draft.peerSiteId}
                                      onChange={(e) => setDelegationDraftBySlot((prev) => ({ ...prev, [slot.id]: { peerSiteId: e.target.value, custodianAddress: '' } }))}
                                    >
                                      {remotePeerSiteIds.map((siteId) => <SelectItem key={siteId} value={siteId} text={siteId} />)}
                                    </Select>
                                  ) : (
                                    <TextInput
                                      id={`cb-wa-del-site-${slot.id}`}
                                      size="sm"
                                      hideLabel
                                      labelText={t('workerAccountsPeerSitePlaceholder')}
                                      placeholder={t('workerAccountsPeerSitePlaceholder')}
                                      value={draft.peerSiteId}
                                      onChange={(e) => setDelegationDraftBySlot((prev) => ({ ...prev, [slot.id]: { ...draft, peerSiteId: e.target.value } }))}
                                    />
                                  )}
                                </div>

                                <div className="cb-dir-inline-field">
                                  {draftRemoteHumans.length > 0 ? (
                                    <Select
                                      id={`cb-wa-del-custodian-${slot.id}`}
                                      size="sm"
                                      hideLabel
                                      labelText={t('workerAccountsCustodianPlaceholder')}
                                      value={draft.custodianAddress || draftRemoteHumans[0]?.address || ''}
                                      onChange={(e) => setDelegationDraftBySlot((prev) => ({ ...prev, [slot.id]: { ...draft, custodianAddress: e.target.value } }))}
                                    >
                                      {draftRemoteHumans.map((h) => <SelectItem key={h.address} value={h.address} text={`${h.displayName} (@${parseIdentityAddress(h.address).shortAtSite})`} />)}
                                    </Select>
                                  ) : (
                                    <TextInput
                                      id={`cb-wa-del-custodian-${slot.id}`}
                                      size="sm"
                                      hideLabel
                                      labelText={t('workerAccountsCustodianPlaceholder')}
                                      placeholder={t('workerAccountsCustodianPlaceholder')}
                                      value={draft.custodianAddress}
                                      onChange={(e) => setDelegationDraftBySlot((prev) => ({ ...prev, [slot.id]: { ...draft, custodianAddress: e.target.value } }))}
                                    />
                                  )}
                                </div>

                                <Button kind="tertiary" size="sm" renderIcon={Share} onClick={() => void handleAddDelegation(slot)}>
                                  {t('workerAccountsDelegateBtn')}
                                </Button>
                              </div>
                            </div>
                          )}
                        </div>
                      )}
                    </Layer>
                  )}

                  {probeNoticeById[slot.id] && <InlineNotification kind="info" lowContrast hideCloseButton title={probeNoticeById[slot.id]} />}
                  {slotErrorById[slot.id] && <InlineNotification kind="error" lowContrast hideCloseButton title={slotErrorById[slot.id]} />}

                  {slot.canLogout && isHomeSite && (
                    <div className="cb-dir-card-footer-end">
                      {slot.health !== 'logged_out' && (
                        <Button
                          kind="tertiary"
                          size="sm"
                          renderIcon={Renew}
                          data-testid={`recheck-slot-btn-${slot.id}`}
                          onClick={() => {
                            setProbeNoticeById((prev) => ({ ...prev, [slot.id]: '' }));
                            void runSlotAction(slot.id, async () => {
                              const res = await probeWorkerAccountSlot(slot.id);
                              if (!res.error) setProbeNoticeById((prev) => ({ ...prev, [slot.id]: t('workerAccountsRecheckSent') }));
                              return res;
                            });
                          }}
                        >
                          {t('workerAccountsRecheckBtn')}
                        </Button>
                      )}
                      <Button kind="secondary" size="sm" renderIcon={Renew} onClick={() => onOpenLogin({ workerAddress: slot.workerAddress, harness: slot.harness, label: slot.label, reloginSlotId: slot.id })}>
                        {t('workerAccountsReloginBtn')}
                      </Button>
                      {confirmLogoutSlotId === slot.id ? (
                        <>
                          <Button kind="ghost" size="sm" onClick={() => setConfirmLogoutSlotId(null)}>{tc('cancel')}</Button>
                          <Button kind="danger" size="sm" renderIcon={Logout} onClick={() => { setConfirmLogoutSlotId(null); void runSlotAction(slot.id, () => logoutWorkerAccountSlot(slot.id)); }}>
                            {t('workerAccountsLogoutConfirmBtn')}
                          </Button>
                        </>
                      ) : (
                        <Button kind="danger--tertiary" size="sm" renderIcon={Logout} disabled={slot.health === 'logged_out'} onClick={() => setConfirmLogoutSlotId(slot.id)}>
                          {t('workerAccountsLogoutBtn')}
                        </Button>
                      )}
                    </div>
                  )}
                </Tile>
              </li>
            );
          })}
        </ul>
      ) : (
        <div className="cb-modal-helper">{normalizedQuery ? t('workerAccountsNoMatch') : t('workerAccountsEmpty')}</div>
      )}
    </section>
  );
});
