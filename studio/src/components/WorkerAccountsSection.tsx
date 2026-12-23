import { useMemo, useState } from 'react';
import type { FormEvent, JSX } from 'react';
import { useStudio } from '../api/studioContext';
import { parseIdentityAddress } from '../api/wakePlan';
import { formatLocalDateTime } from '../lib/localTime';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useSliceT } from '../i18n/index';
import type {
  SlotExternalPolicy,
  SlotHealth,
  SlotLocalPolicy,
  WorkerAccountSlot,
} from '../types/models';
import { IdentityBadge } from './IdentityBadge';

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

function healthBadgeClass(health: SlotHealth): string {
  if (health === 'ready') return 'ok';
  if (health === 'logged_out') return 'err';
  return 'warn';
}

function quotaFillClass(pct: number, health: SlotHealth): string {
  if (health === 'logged_out' || health === 'exhausted' || pct < 15) return 'err';
  if (health === 'auth_expired' || pct < 40) return 'warn';
  return 'ok';
}

function clampPct(pct: number): number {
  if (!Number.isFinite(pct)) return 0;
  return Math.max(0, Math.min(100, Math.round(pct)));
}

export function WorkerAccountsSection({
  query,
  onOpenLogin,
}: WorkerAccountsSectionProps): JSX.Element {
  const {
    viewer,
    peeringEnabled,
    sites,
    identities,
    workerResources,
    workerAccounts,
    teams,
    peerRequests,
    updateWorkerAccountSlot,
    logoutWorkerAccountSlot,
    requestBorrowWorkerAccountSlot,
  } = useStudio();
  const t = useSliceT(IDENTITY_MESSAGES);

  const localSite = useMemo(() => {
    const parsed = parseIdentityAddress(viewer);
    const viewerId = identities.find((id) => id.address === viewer || id.address === parsed.canonical);
    return viewerId?.site || parsed.site || '';
  }, [identities, viewer]);

  const localWorkers = useMemo(() => {
    if (!localSite) return workerResources;
    return workerResources.filter((w) => w.site === localSite);
  }, [localSite, workerResources]);

  const [selectedWorkerAddr, setSelectedWorkerAddr] = useState<string>('');
  const [newLabel, setNewLabel] = useState<string>('');
  const [borrowStateBySlot, setBorrowStateBySlot] = useState<
    Record<string, 'sending' | 'sent' | 'already_allowed' | string>
  >({});
  const [confirmLogoutSlotId, setConfirmLogoutSlotId] = useState<string | null>(null);
  const [delegationDraftBySlot, setDelegationDraftBySlot] = useState<
    Record<string, { peerSiteId: string; custodianAddress: string }>
  >({});
  const [slotErrorById, setSlotErrorById] = useState<Record<string, string>>({});

  const effectiveWorkerAddr = localWorkers.some((w) => w.address === selectedWorkerAddr)
    ? selectedWorkerAddr
    : (localWorkers[0]?.address ?? '');

  const localTeams = useMemo(
    () => (localSite ? teams.filter((tm) => tm.siteId === localSite) : teams),
    [localSite, teams],
  );

  const remotePeerSiteIds = useMemo(() => {
    const set = new Set<string>();
    for (const s of sites) {
      if (s.id && s.id !== localSite) set.add(s.id);
    }
    for (const req of peerRequests) {
      if (req.status === 'approved' && req.peerSiteId && req.peerSiteId !== localSite) {
        set.add(req.peerSiteId);
      }
    }
    return [...set].sort();
  }, [localSite, peerRequests, sites]);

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
      [
        slot.label,
        slot.harness,
        slot.workerAddress,
        slot.originSite,
        slot.ownerAddress,
        slot.custodianAddress ?? '',
        slot.health,
        slot.localPolicy,
        slot.externalPolicy,
        slot.quotaHint ?? '',
      ]
        .join(' ')
        .toLowerCase()
        .includes(normalizedQuery),
    );
  }, [normalizedQuery, workerAccounts]);

  const handleLoginSubmit = (e: FormEvent<HTMLFormElement>): void => {
    e.preventDefault();
    const worker = localWorkers.find((w) => w.address === effectiveWorkerAddr);
    if (!worker) return;
    onOpenLogin({
      workerAddress: worker.address,
      harness: worker.harness,
      label: newLabel.trim() || undefined,
    });
    setNewLabel('');
  };

  const translateHealth = (health: SlotHealth): string => {
    switch (health) {
      case 'ready':
        return t('workerAccountsHealthReady');
      case 'exhausted':
        return t('workerAccountsHealthExhausted');
      case 'auth_expired':
        return t('workerAccountsHealthAuthExpired');
      case 'logged_out':
        return t('workerAccountsHealthLoggedOut');
    }
  };

  const translateLocalPolicy = (policy: SlotLocalPolicy): string => {
    switch (policy) {
      case 'owner_only':
        return t('workerAccountsPolicyOwnerOnly');
      case 'allow_borrow':
        return t('workerAccountsPolicyAllowBorrow');
      case 'allow_team':
        return t('workerAccountsPolicyAllowTeam');
      case 'allow_global':
        return t('workerAccountsPolicyAllowGlobal');
    }
  };

  const handleLocalPolicyChange = async (slot: WorkerAccountSlot, nextPolicy: SlotLocalPolicy) => {
    setSlotErrorById((prev) => ({ ...prev, [slot.id]: '' }));
    const res = await updateWorkerAccountSlot(slot.id, { localPolicy: nextPolicy });
    if (res.error) {
      setSlotErrorById((prev) => ({ ...prev, [slot.id]: res.error! }));
    }
  };

  const handleToggleTeam = async (slot: WorkerAccountSlot, teamId: string) => {
    setSlotErrorById((prev) => ({ ...prev, [slot.id]: '' }));
    const has = slot.teamIds.includes(teamId);
    const nextTeamIds = has
      ? slot.teamIds.filter((id) => id !== teamId)
      : [...slot.teamIds, teamId];
    const res = await updateWorkerAccountSlot(slot.id, { teamIds: nextTeamIds });
    if (res.error) {
      setSlotErrorById((prev) => ({ ...prev, [slot.id]: res.error! }));
    }
  };

  const handleExternalPolicyChange = async (
    slot: WorkerAccountSlot,
    nextExternal: SlotExternalPolicy,
  ) => {
    setSlotErrorById((prev) => ({ ...prev, [slot.id]: '' }));
    const res = await updateWorkerAccountSlot(slot.id, {
      externalPolicy: nextExternal,
      ...(nextExternal === 'local_only' ? { delegations: [] } : {}),
    });
    if (res.error) {
      setSlotErrorById((prev) => ({ ...prev, [slot.id]: res.error! }));
    }
  };

  const handleAddDelegation = async (slot: WorkerAccountSlot) => {
    const draft = delegationDraftBySlot[slot.id];
    const peerSiteId = (draft?.peerSiteId ?? remotePeerSiteIds[0] ?? '').trim();
    const knownRemoteHumans = remoteHumansBySite.get(peerSiteId) ?? [];
    const custodianAddress = (
      draft?.custodianAddress ||
      knownRemoteHumans[0]?.address ||
      ''
    ).trim();
    if (!peerSiteId || !custodianAddress) return;
    setSlotErrorById((prev) => ({ ...prev, [slot.id]: '' }));
    const nextDelegations = [
      ...slot.delegations.filter((d) => d.peerSiteId !== peerSiteId),
      { peerSiteId, custodianAddress },
    ];
    const res = await updateWorkerAccountSlot(slot.id, {
      externalPolicy: 'share_control',
      delegations: nextDelegations,
    });
    if (res.error) {
      setSlotErrorById((prev) => ({ ...prev, [slot.id]: res.error! }));
    } else {
      setDelegationDraftBySlot((prev) => ({
        ...prev,
        [slot.id]: { peerSiteId, custodianAddress: '' },
      }));
    }
  };

  const handleRemoveDelegation = async (slot: WorkerAccountSlot, peerSiteId: string) => {
    setSlotErrorById((prev) => ({ ...prev, [slot.id]: '' }));
    const nextDelegations = slot.delegations.filter((d) => d.peerSiteId !== peerSiteId);
    const res = await updateWorkerAccountSlot(slot.id, { delegations: nextDelegations });
    if (res.error) {
      setSlotErrorById((prev) => ({ ...prev, [slot.id]: res.error! }));
    }
  };

  const handleBorrow = async (slot: WorkerAccountSlot) => {
    setBorrowStateBySlot((prev) => ({ ...prev, [slot.id]: 'sending' }));
    const res = await requestBorrowWorkerAccountSlot(slot.id);
    if (res.error) {
      setBorrowStateBySlot((prev) => ({ ...prev, [slot.id]: res.error! }));
    } else if (res.result?.status === 'already_allowed') {
      setBorrowStateBySlot((prev) => ({ ...prev, [slot.id]: 'already_allowed' }));
    } else {
      setBorrowStateBySlot((prev) => ({ ...prev, [slot.id]: 'sent' }));
    }
  };

  const handleLogout = async (slot: WorkerAccountSlot) => {
    setSlotErrorById((prev) => ({ ...prev, [slot.id]: '' }));
    setConfirmLogoutSlotId(null);
    const res = await logoutWorkerAccountSlot(slot.id);
    if (res.error) {
      setSlotErrorById((prev) => ({ ...prev, [slot.id]: res.error! }));
    }
  };

  const canShowFederationControls = peeringEnabled || remotePeerSiteIds.length > 0;

  return (
    <div data-testid="worker-accounts-section">
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          gap: '6px',
          fontSize: '12px',
          fontWeight: 600,
          marginBottom: '8px',
        }}
      >
        <span>{t('workerAccountsHeading')}</span>
        <span className="gl-badge">{filteredSlots.length}</span>
      </div>

      {localWorkers.length > 0 ? (
        <form onSubmit={handleLoginSubmit} className="wa-toolbar">
          <select
            value={effectiveWorkerAddr}
            onChange={(e) => setSelectedWorkerAddr(e.target.value)}
            aria-label={t('workerAccountsWorkerAria')}
            style={{ fontSize: '12px', padding: '4px 8px' }}
          >
            {localWorkers.map((w) => (
              <option key={w.address} value={w.address}>
                {w.name} ({w.harness}@{w.site})
              </option>
            ))}
          </select>
          <input
            type="text"
            value={newLabel}
            onChange={(e) => setNewLabel(e.target.value)}
            placeholder={t('workerAccountsLabelPlaceholder')}
            aria-label={t('workerAccountsLabelAria')}
            style={{ flex: 1, minWidth: '150px', fontSize: '12px', padding: '4px 8px' }}
          />
          <button
            type="submit"
            className="btn-sm btn-confirm"
            disabled={!effectiveWorkerAddr}
            data-testid="login-account-btn"
          >
            {t('workerAccountsLoginBtn')}
          </button>
        </form>
      ) : (
        <div style={{ fontSize: '12px', color: 'var(--text-muted)', marginBottom: '8px' }}>
          {t('workerAccountsNoLocalWorkers')}
        </div>
      )}

      {filteredSlots.length > 0 ? (
        <div className="dir-grid">
          {filteredSlots.map((slot) => {
            const pct = clampPct(slot.remainingPct);
            const isDelegated = Boolean(localSite && slot.originSite !== localSite);
            const isHomeSite = !localSite || slot.originSite === localSite;
            const borrowState = borrowStateBySlot[slot.id];
            const draft = delegationDraftBySlot[slot.id] ?? {
              peerSiteId: remotePeerSiteIds[0] ?? '',
              custodianAddress: '',
            };
            const draftRemoteHumans = remoteHumansBySite.get(draft.peerSiteId) ?? [];

            return (
              <div
                key={slot.id}
                className="dir-card"
                data-testid={`worker-account-card-${slot.id}`}
              >
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'flex-start',
                    gap: '6px',
                    flexWrap: 'wrap',
                  }}
                >
                  <div style={{ minWidth: 0, flex: 1 }}>
                    <div
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        gap: '5px',
                        flexWrap: 'wrap',
                      }}
                    >
                      <strong style={{ fontSize: '13px' }}>{slot.label}</strong>
                      <span className="gl-badge purple" style={{ padding: '0 6px', fontSize: '11px' }}>
                        {slot.harness}
                      </span>
                      {isDelegated ? (
                        <span className="gl-badge blue" style={{ padding: '0 6px', fontSize: '11px' }}>
                          {t('workerAccountsDelegatedBadge')}
                        </span>
                      ) : null}
                    </div>
                    <div className="mono" style={{ fontSize: '11px', color: 'var(--text-muted)' }}>
                      {slot.workerAddress}
                    </div>
                  </div>
                  <span
                    className={`gl-badge ${healthBadgeClass(slot.health)}`}
                    style={{ padding: '1px 7px', fontSize: '11px' }}
                  >
                    {translateHealth(slot.health)}
                  </span>
                </div>

                {slot.health === 'exhausted' && slot.resetAt ? (
                  <div style={{ fontSize: '11px', color: 'var(--amber)' }}>
                    {t('workerAccountsResetAt', { time: formatLocalDateTime(slot.resetAt) })}
                  </div>
                ) : null}

                <div className="wa-quota-wrap">
                  <div className="wa-quota-head">
                    <strong>{t('workerAccountsRemainingPct', { pct })}</strong>
                    <span style={{ fontSize: '11px', color: 'var(--text-muted)' }}>
                      {t('workerAccountsUsageMeta', {
                        turns: slot.activeTurnCount,
                        agents: slot.boundAgentCount,
                      })}
                    </span>
                  </div>
                  <div
                    className="wa-quota-bar"
                    role="progressbar"
                    aria-valuenow={pct}
                    aria-valuemin={0}
                    aria-valuemax={100}
                  >
                    <div
                      className={`wa-quota-fill ${quotaFillClass(pct, slot.health)}`}
                      style={{ width: `${pct}%` }}
                    />
                  </div>
                  {slot.quotaHint ? (
                    <div className="mono" style={{ fontSize: '10.5px', color: 'var(--text-muted)' }}>
                      {slot.quotaHint}
                    </div>
                  ) : null}
                </div>

                <div className="wa-meta-row">
                  <span>{t('workerAccountsOwnerLabel')}:</span>
                  <IdentityBadge address={slot.ownerAddress} disablePopover />
                </div>

                {slot.custodianAddress ? (
                  <div className="wa-meta-row">
                    <span>{t('workerAccountsCustodianLabel')}:</span>
                    <IdentityBadge address={slot.custodianAddress} disablePopover />
                  </div>
                ) : null}

                <div style={{ display: 'flex', alignItems: 'center', gap: '4px', flexWrap: 'wrap' }}>
                  <span className="gl-badge" style={{ padding: '0 6px', fontSize: '11px' }}>
                    {translateLocalPolicy(slot.localPolicy)}
                  </span>
                  {isHomeSite ? (
                    <span className="gl-badge" style={{ padding: '0 6px', fontSize: '11px' }}>
                      {slot.externalPolicy === 'share_control'
                        ? t('workerAccountsExternalSharedCount', {
                            count: slot.delegations.length,
                          })
                        : t('workerAccountsExternalLocalOnly')}
                    </span>
                  ) : null}
                </div>

                {slot.viewerAccess === 'borrowable' && slot.health !== 'logged_out' ? (
                  <div style={{ display: 'flex', flexDirection: 'column', gap: '4px', marginTop: '2px' }}>
                    <button
                      type="button"
                      className="btn-sm btn-confirm"
                      disabled={borrowState === 'sending' || borrowState === 'sent'}
                      data-testid={`request-borrow-btn-${slot.id}`}
                      onClick={() => void handleBorrow(slot)}
                    >
                      {borrowState === 'sending'
                        ? t('workerAccountsBorrowSending')
                        : t('workerAccountsRequestBorrowBtn')}
                    </button>
                    {borrowState === 'sent' ? (
                      <div style={{ fontSize: '11px', color: 'var(--green)' }}>
                        {t('workerAccountsBorrowSent')}
                      </div>
                    ) : borrowState === 'already_allowed' ? (
                      <div style={{ fontSize: '11px', color: 'var(--green)' }}>
                        {t('workerAccountsBorrowAlreadyAllowed')}
                      </div>
                    ) : borrowState && borrowState !== 'sending' ? (
                      <div style={{ fontSize: '11px', color: 'var(--red)' }}>{borrowState}</div>
                    ) : null}
                  </div>
                ) : null}

                {slot.canManagePolicy ? (
                  <div className="wa-controls-box">
                    <label
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: '6px',
                        fontSize: '11.5px',
                      }}
                    >
                      <span style={{ color: 'var(--text-muted)', fontWeight: 600 }}>
                        {t('workerAccountsLocalPolicyLabel')}
                      </span>
                      <select
                        value={slot.localPolicy}
                        aria-label={`${slot.label} ${t('workerAccountsLocalPolicyLabel')}`}
                        data-testid={`slot-local-policy-${slot.id}`}
                        onChange={(e) =>
                          void handleLocalPolicyChange(slot, e.target.value as SlotLocalPolicy)
                        }
                        style={{ fontSize: '11.5px', padding: '2px 6px' }}
                      >
                        <option value="owner_only">{t('workerAccountsPolicyOwnerOnly')}</option>
                        <option value="allow_borrow">{t('workerAccountsPolicyAllowBorrow')}</option>
                        <option value="allow_team">{t('workerAccountsPolicyAllowTeam')}</option>
                        <option value="allow_global">{t('workerAccountsPolicyAllowGlobal')}</option>
                      </select>
                    </label>

                    {slot.localPolicy === 'allow_team' ? (
                      <div style={{ display: 'flex', flexDirection: 'column', gap: '4px' }}>
                        <div style={{ fontSize: '11px', fontWeight: 600, color: 'var(--text-muted)' }}>
                          {t('workerAccountsTeamsLabel')}
                        </div>
                        {localTeams.length > 0 ? (
                          <div className="wa-team-pills">
                            {localTeams.map((team) => {
                              const checked = slot.teamIds.includes(team.id);
                              return (
                                <label
                                  key={team.id}
                                  className={`wa-team-pill${checked ? ' active' : ''}`}
                                >
                                  <input
                                    type="checkbox"
                                    checked={checked}
                                    onChange={() => void handleToggleTeam(slot, team.id)}
                                    style={{ margin: 0 }}
                                  />
                                  <span>{team.name}</span>
                                </label>
                              );
                            })}
                          </div>
                        ) : (
                          <div style={{ fontSize: '11px', color: 'var(--text-muted)' }}>
                            {t('workerAccountsNoTeamsHint')}
                          </div>
                        )}
                      </div>
                    ) : null}

                    {isHomeSite && canShowFederationControls ? (
                      <div style={{ display: 'flex', flexDirection: 'column', gap: '5px' }}>
                        <label
                          style={{
                            display: 'flex',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: '6px',
                            fontSize: '11.5px',
                          }}
                        >
                          <span style={{ color: 'var(--text-muted)', fontWeight: 600 }}>
                            {t('workerAccountsExternalPolicyLabel')}
                          </span>
                          <select
                            value={slot.externalPolicy}
                            aria-label={`${slot.label} ${t('workerAccountsExternalPolicyLabel')}`}
                            data-testid={`slot-external-policy-${slot.id}`}
                            onChange={(e) =>
                              void handleExternalPolicyChange(
                                slot,
                                e.target.value as SlotExternalPolicy,
                              )
                            }
                            style={{ fontSize: '11.5px', padding: '2px 6px' }}
                          >
                            <option value="local_only">{t('workerAccountsExternalLocalOnly')}</option>
                            <option value="share_control">
                              {t('workerAccountsExternalShareControl')}
                            </option>
                          </select>
                        </label>

                        {slot.externalPolicy === 'share_control' ? (
                          <div style={{ display: 'flex', flexDirection: 'column', gap: '4px' }}>
                            <div style={{ fontSize: '11px', fontWeight: 600, color: 'var(--text-muted)' }}>
                              {t('workerAccountsDelegationsLabel')}
                            </div>
                            {slot.delegations.length > 0 ? (
                              <div style={{ display: 'flex', flexWrap: 'wrap', gap: '4px' }}>
                                {slot.delegations.map((del) => (
                                  <span
                                    key={del.peerSiteId}
                                    className="gl-badge"
                                    style={{ padding: '1px 6px', fontSize: '11px', gap: '4px' }}
                                  >
                                    <code className="mono">{del.peerSiteId}</code>
                                    <span>&rarr;</span>
                                    <IdentityBadge address={del.custodianAddress} disablePopover />
                                    <button
                                      type="button"
                                      aria-label={t('workerAccountsRemoveDelegationAria', {
                                        site: del.peerSiteId,
                                      })}
                                      onClick={() => void handleRemoveDelegation(slot, del.peerSiteId)}
                                      style={{
                                        border: 'none',
                                        background: 'transparent',
                                        padding: '0 2px',
                                        fontSize: '12px',
                                        lineHeight: 1,
                                        color: 'var(--text-muted)',
                                      }}
                                    >
                                      &times;
                                    </button>
                                  </span>
                                ))}
                              </div>
                            ) : null}

                            <div style={{ display: 'flex', gap: '4px', flexWrap: 'wrap' }}>
                              {remotePeerSiteIds.length > 0 ? (
                                <select
                                  value={draft.peerSiteId}
                                  onChange={(e) =>
                                    setDelegationDraftBySlot((prev) => ({
                                      ...prev,
                                      [slot.id]: {
                                        peerSiteId: e.target.value,
                                        custodianAddress: '',
                                      },
                                    }))
                                  }
                                  style={{ fontSize: '11px', padding: '2px 5px' }}
                                >
                                  {remotePeerSiteIds.map((siteId) => (
                                    <option key={siteId} value={siteId}>
                                      {siteId}
                                    </option>
                                  ))}
                                </select>
                              ) : (
                                <input
                                  type="text"
                                  value={draft.peerSiteId}
                                  onChange={(e) =>
                                    setDelegationDraftBySlot((prev) => ({
                                      ...prev,
                                      [slot.id]: {
                                        ...draft,
                                        peerSiteId: e.target.value,
                                      },
                                    }))
                                  }
                                  placeholder={t('workerAccountsPeerSitePlaceholder')}
                                  style={{ width: '90px', fontSize: '11px', padding: '2px 5px' }}
                                />
                              )}

                              {draftRemoteHumans.length > 0 ? (
                                <select
                                  value={draft.custodianAddress || draftRemoteHumans[0]?.address || ''}
                                  onChange={(e) =>
                                    setDelegationDraftBySlot((prev) => ({
                                      ...prev,
                                      [slot.id]: {
                                        ...draft,
                                        custodianAddress: e.target.value,
                                      },
                                    }))
                                  }
                                  style={{ flex: 1, minWidth: '110px', fontSize: '11px', padding: '2px 5px' }}
                                >
                                  {draftRemoteHumans.map((h) => (
                                    <option key={h.address} value={h.address}>
                                      {h.displayName} (@{parseIdentityAddress(h.address).shortAtSite})
                                    </option>
                                  ))}
                                </select>
                              ) : (
                                <input
                                  type="text"
                                  value={draft.custodianAddress}
                                  onChange={(e) =>
                                    setDelegationDraftBySlot((prev) => ({
                                      ...prev,
                                      [slot.id]: {
                                        ...draft,
                                        custodianAddress: e.target.value,
                                      },
                                    }))
                                  }
                                  placeholder={t('workerAccountsCustodianPlaceholder')}
                                  style={{ flex: 1, minWidth: '120px', fontSize: '11px', padding: '2px 5px' }}
                                />
                              )}

                              <button
                                type="button"
                                className="gl-gate-mini-btn"
                                onClick={() => void handleAddDelegation(slot)}
                              >
                                {t('workerAccountsDelegateBtn')}
                              </button>
                            </div>
                          </div>
                        ) : null}
                      </div>
                    ) : null}
                  </div>
                ) : null}

                {slotErrorById[slot.id] ? (
                  <div style={{ fontSize: '11px', color: 'var(--red)' }}>{slotErrorById[slot.id]}</div>
                ) : null}

                {slot.canLogout && isHomeSite ? (
                  <div
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'flex-end',
                      gap: '6px',
                      marginTop: 'auto',
                      paddingTop: '4px',
                    }}
                  >
                    <button
                      type="button"
                      className="btn-sm"
                      onClick={() =>
                        onOpenLogin({
                          workerAddress: slot.workerAddress,
                          harness: slot.harness,
                          label: slot.label,
                          reloginSlotId: slot.id,
                        })
                      }
                    >
                      {t('workerAccountsReloginBtn')}
                    </button>
                    {confirmLogoutSlotId === slot.id ? (
                      <button
                        type="button"
                        className="btn-sm btn-danger"
                        onClick={() => void handleLogout(slot)}
                      >
                        {t('workerAccountsLogoutConfirmBtn')}
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="btn-sm btn-danger"
                        disabled={slot.health === 'logged_out'}
                        onClick={() => setConfirmLogoutSlotId(slot.id)}
                      >
                        {t('workerAccountsLogoutBtn')}
                      </button>
                    )}
                  </div>
                ) : null}
              </div>
            );
          })}
        </div>
      ) : (
        <div style={{ fontSize: '12px', color: 'var(--text-muted)' }}>
          {normalizedQuery ? t('workerAccountsNoMatch') : t('workerAccountsEmpty')}
        </div>
      )}
    </div>
  );
}
