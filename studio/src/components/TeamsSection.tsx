import { useMemo, useState } from 'react';
import type { FormEvent, JSX } from 'react';
import { useStudio } from '../api/studioContext';
import { parseIdentityAddress } from '../api/wakePlan';
import { formatVisibleAddress } from '../lib/identityPrettifier';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useSliceT } from '../i18n/index';
import { IdentityBadge } from './IdentityBadge';

export interface TeamsSectionProps {
  query: string;
}

export function TeamsSection({ query }: TeamsSectionProps): JSX.Element {
  const {
    viewer,
    identities,
    teams,
    createTeam,
    deleteTeam,
    addTeamMember,
    removeTeamMember,
  } = useStudio();
  const t = useSliceT(IDENTITY_MESSAGES);

  const [newName, setNewName] = useState('');
  const [newDesc, setNewDesc] = useState('');
  const [creating, setCreating] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selectedMemberByTeam, setSelectedMemberByTeam] = useState<Record<string, string>>({});

  const localSite = useMemo(() => {
    const parsed = parseIdentityAddress(viewer);
    const viewerId = identities.find((id) => id.address === viewer || id.address === parsed.canonical);
    return viewerId?.site || parsed.site || '';
  }, [identities, viewer]);

  const sameSiteHumans = useMemo(
    () =>
      identities.filter((id) => {
        if (id.kind !== 'human') return false;
        const site = id.site || parseIdentityAddress(id.address).site;
        return !localSite || site === localSite;
      }),
    [identities, localSite],
  );

  const normalizedQuery = query.trim().toLowerCase();
  const filteredTeams = useMemo(() => {
    if (!normalizedQuery) return teams;
    return teams.filter((team) =>
      [
        team.name,
        team.description,
        team.siteId,
        team.creatorAddress,
        ...team.members.map((m) => m.address),
      ]
        .join(' ')
        .toLowerCase()
        .includes(normalizedQuery),
    );
  }, [normalizedQuery, teams]);

  const handleCreateSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    const cleanName = newName.trim();
    if (!cleanName || creating) return;
    setCreating(true);
    setError(null);
    const res = await createTeam({
      name: cleanName,
      description: newDesc.trim() || undefined,
    });
    setCreating(false);
    if (res.error) {
      setError(res.error);
      return;
    }
    setNewName('');
    setNewDesc('');
  };

  return (
    <div data-testid="teams-section">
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
        <span>{t('teamsHeading')}</span>
        <span className="gl-badge">{filteredTeams.length}</span>
      </div>

      <form onSubmit={(e) => void handleCreateSubmit(e)} className="wa-toolbar">
        <input
          type="text"
          value={newName}
          onChange={(e) => setNewName(e.target.value)}
          placeholder={t('teamsNewNamePlaceholder')}
          aria-label={t('teamsNewNamePlaceholder')}
          style={{ flex: 1, minWidth: '140px', fontSize: '12px', padding: '4px 8px' }}
        />
        <input
          type="text"
          value={newDesc}
          onChange={(e) => setNewDesc(e.target.value)}
          placeholder={t('teamsNewDescPlaceholder')}
          aria-label={t('teamsNewDescPlaceholder')}
          style={{ flex: 2, minWidth: '160px', fontSize: '12px', padding: '4px 8px' }}
        />
        <button
          type="submit"
          className="btn-sm btn-confirm"
          disabled={!newName.trim() || creating}
          data-testid="create-team-btn"
        >
          {t('teamsCreateBtn')}
        </button>
      </form>

      {error ? (
        <div className="gl-form-error" role="alert" style={{ marginBottom: '8px' }}>
          {error}
        </div>
      ) : null}

      {filteredTeams.length > 0 ? (
        <div className="dir-grid">
          {filteredTeams.map((team) => {
            const memberAddrSet = new Set(
              team.members.map((m) => parseIdentityAddress(m.address).canonical),
            );
            const availableHumans = sameSiteHumans.filter(
              (h) => !memberAddrSet.has(parseIdentityAddress(h.address).canonical),
            );
            const storedChoice = selectedMemberByTeam[team.id];
            const selectedAddr = availableHumans.some((h) => h.address === storedChoice)
              ? (storedChoice ?? '')
              : (availableHumans[0]?.address ?? '');

            return (
              <div key={team.id} className="dir-card" data-testid={`team-card-${team.id}`}>
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: '6px',
                  }}
                >
                  <strong style={{ fontSize: '13px' }}>{team.name}</strong>
                  <span className="gl-badge" style={{ padding: '0 6px', fontSize: '11px' }}>
                    {t('teamsMemberCount', { count: team.members.length })}
                  </span>
                </div>

                {team.description ? (
                  <div style={{ fontSize: '12px', color: 'var(--text-secondary)' }}>
                    {team.description}
                  </div>
                ) : null}

                {team.members.length > 0 ? (
                  <div style={{ display: 'flex', flexWrap: 'wrap', gap: '4px' }}>
                    {team.members.map((member) => (
                      <span
                        key={member.address}
                        className="gl-badge"
                        style={{ padding: '1px 6px', fontSize: '11px', gap: '4px' }}
                      >
                        <IdentityBadge address={member.address} disablePopover />
                        {team.canManage ? (
                          <button
                            type="button"
                            aria-label={t('teamsRemoveMemberAria', {
                              addr: formatVisibleAddress(member.address),
                            })}
                            onClick={() => void removeTeamMember(team.id, member.address)}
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
                        ) : null}
                      </span>
                    ))}
                  </div>
                ) : (
                  <div style={{ fontSize: '11.5px', color: 'var(--text-muted)' }}>
                    {t('teamsNoMembers')}
                  </div>
                )}

                {team.canManage ? (
                  <div
                    style={{
                      display: 'flex',
                      flexDirection: 'column',
                      gap: '6px',
                      paddingTop: '6px',
                      borderTop: '1px solid var(--border-subtle)',
                      marginTop: 'auto',
                    }}
                  >
                    <div style={{ display: 'flex', alignItems: 'center', gap: '4px' }}>
                      <select
                        value={selectedAddr}
                        aria-label={t('teamsAddMemberAria', { name: team.name })}
                        disabled={availableHumans.length === 0}
                        onChange={(e) =>
                          setSelectedMemberByTeam((prev) => ({
                            ...prev,
                            [team.id]: e.target.value,
                          }))
                        }
                        style={{ flex: 1, minWidth: 0, fontSize: '11.5px', padding: '2px 6px' }}
                      >
                        {availableHumans.length > 0 ? (
                          availableHumans.map((h) => (
                            <option key={h.address} value={h.address}>
                              {h.displayName} (@{parseIdentityAddress(h.address).shortAtSite})
                            </option>
                          ))
                        ) : (
                          <option value="">{t('teamsAllHumansInTeam')}</option>
                        )}
                      </select>
                      <button
                        type="button"
                        className="gl-gate-mini-btn"
                        disabled={!selectedAddr || availableHumans.length === 0}
                        onClick={() => {
                          if (selectedAddr) {
                            void addTeamMember(team.id, selectedAddr);
                          }
                        }}
                      >
                        {t('teamsAddMemberBtn')}
                      </button>
                    </div>
                    <div style={{ display: 'flex', justifyContent: 'flex-end' }}>
                      <button
                        type="button"
                        className="btn-sm btn-danger"
                        onClick={() => void deleteTeam(team.id)}
                      >
                        {t('teamsDeleteBtn')}
                      </button>
                    </div>
                  </div>
                ) : null}
              </div>
            );
          })}
        </div>
      ) : (
        <div style={{ fontSize: '12px', color: 'var(--text-muted)' }}>
          {normalizedQuery ? t('teamsNoMatch') : t('teamsEmpty')}
        </div>
      )}
    </div>
  );
}
