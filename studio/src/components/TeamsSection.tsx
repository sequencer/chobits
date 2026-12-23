import { useMemo, useState } from 'react';
import type { FormEvent, JSX } from 'react';
import {
  Button,
  DismissibleTag,
  InlineNotification,
  Layer,
  Select,
  SelectItem,
  Tag,
  TextInput,
  Tile,
} from '@carbon/react';
import { Add, TrashCan } from '@carbon/icons-react';
import { useStudio } from '../api/studioContext';
import { parseIdentityAddress } from '../api/wakePlan';
import { formatVisibleAddress } from '../lib/identityPrettifier';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useSliceT } from '../i18n/index';
import '../features/modals/modals.scss';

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
    <section className="cb-teams-section" data-testid="teams-section">
      <div className="cb-dir-section-head">
        <h3 className="cb-dir-section-title">{t('teamsHeading')}</h3>
        <Tag size="sm" type="cool-gray">
          {filteredTeams.length}
        </Tag>
      </div>

      <Layer>
        <form onSubmit={(e) => void handleCreateSubmit(e)} className="cb-teams-toolbar">
          <div className="cb-dir-inline-field">
            <TextInput
              id="cb-team-create-name"
              size="sm"
              labelText={t('teamsNewNamePlaceholder')}
              hideLabel
              placeholder={t('teamsNewNamePlaceholder')}
              value={newName}
              onChange={(e) => setNewName(e.target.value)}
            />
          </div>
          <div className="cb-dir-inline-field-wide">
            <TextInput
              id="cb-team-create-desc"
              size="sm"
              labelText={t('teamsNewDescPlaceholder')}
              hideLabel
              placeholder={t('teamsNewDescPlaceholder')}
              value={newDesc}
              onChange={(e) => setNewDesc(e.target.value)}
            />
          </div>
          <Button
            type="submit"
            kind="primary"
            size="sm"
            renderIcon={Add}
            disabled={!newName.trim() || creating}
            data-testid="create-team-btn"
          >
            {t('teamsCreateBtn').replace(/^\+\s*/, '')}
          </Button>
        </form>
      </Layer>

      {error ? (
        <InlineNotification kind="error" lowContrast hideCloseButton title={error} />
      ) : null}

      {filteredTeams.length > 0 ? (
        <ul className="cb-dir-grid">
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
              <li key={team.id} className="cb-dir-grid-item">
                <Tile className="cb-dir-card" data-testid={`team-card-${team.id}`}>
                    <div className="cb-dir-card-head">
                      <h4 className="cb-dir-card-title">{team.name}</h4>
                      <Tag size="sm" type="cool-gray">
                        {t('teamsMemberCount', { count: team.members.length })}
                      </Tag>
                    </div>

                    {team.description ? (
                      <div className="cb-dir-card-subtitle">{team.description}</div>
                    ) : null}

                    {team.members.length > 0 ? (
                      <div className="cb-dir-tag-row">
                        {team.members.map((member) => {
                          const visible = formatVisibleAddress(member.address);
                          if (team.canManage) {
                            return (
                              <DismissibleTag
                                key={member.address}
                                size="sm"
                                type="blue"
                                text={`@${visible}`}
                                title={t('teamsRemoveMemberAria', { addr: visible })}
                                dismissTooltipLabel={t('teamsRemoveMemberAria', { addr: visible })}
                                onClose={() => void removeTeamMember(team.id, member.address)}
                              />
                            );
                          }
                          return (
                            <Tag key={member.address} size="sm" type="cool-gray">
                              @{visible}
                            </Tag>
                          );
                        })}
                      </div>
                    ) : (
                      <div className="cb-modal-helper">{t('teamsNoMembers')}</div>
                    )}

                    {team.canManage ? (
                      <div className="cb-dir-divider">
                        <Layer>
                          <div className="cb-dir-inline-form">
                            <div className="cb-dir-inline-field">
                              <Select
                                id={`cb-team-add-member-${team.id}`}
                                size="sm"
                                hideLabel
                                labelText={t('teamsAddMemberAria', { name: team.name })}
                                value={selectedAddr}
                                disabled={availableHumans.length === 0}
                                onChange={(e) =>
                                  setSelectedMemberByTeam((prev) => ({
                                    ...prev,
                                    [team.id]: e.target.value,
                                  }))
                                }
                              >
                                {availableHumans.length > 0 ? (
                                  availableHumans.map((h) => (
                                    <SelectItem
                                      key={h.address}
                                      value={h.address}
                                      text={`${h.displayName} (@${parseIdentityAddress(h.address).shortAtSite})`}
                                    />
                                  ))
                                ) : (
                                  <SelectItem value="" text={t('teamsAllHumansInTeam')} />
                                )}
                              </Select>
                            </div>
                            <Button
                              kind="tertiary"
                              size="sm"
                              renderIcon={Add}
                              disabled={!selectedAddr || availableHumans.length === 0}
                              onClick={() => {
                                if (selectedAddr) {
                                  void addTeamMember(team.id, selectedAddr);
                                }
                              }}
                            >
                              {t('teamsAddMemberBtn')}
                            </Button>
                          </div>
                        </Layer>

                        <div className="cb-dir-card-footer-end">
                          <Button
                            kind="danger--tertiary"
                            size="sm"
                            renderIcon={TrashCan}
                            onClick={() => void deleteTeam(team.id)}
                          >
                            {t('teamsDeleteBtn')}
                          </Button>
                        </div>
                      </div>
                    ) : null}
                  </Tile>
              </li>
            );
          })}
        </ul>
      ) : (
        <div className="cb-modal-helper">
          {normalizedQuery ? t('teamsNoMatch') : t('teamsEmpty')}
        </div>
      )}
    </section>
  );
}
