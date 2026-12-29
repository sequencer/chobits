import { memo, useMemo, useState } from 'react';
import type { FormEvent, JSX } from 'react';
import { Button, DismissibleTag, InlineNotification, Layer, Modal, TextInput, Tile } from '@carbon/react';
import { DropdownField } from './DropdownField';
import { FastTag as Tag } from './FastCarbon';
import { Add, TrashCan } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../api/studioContext';
import { parseIdentityAddress } from '../api/wakePlan';
import { formatVisibleAddress } from '../lib/identityPrettifier';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useI18n, useSliceT } from '../i18n/index';
import type { StudioTeam } from '../types/models';
import '../features/modals/modals.scss';
import '../styles/carbon-form-controls.scss';
import '../styles/carbon-tooltip.scss';

export interface TeamsSectionProps {
  query: string;
}

export const TeamsSection = memo(function TeamsSection({ query }: TeamsSectionProps): JSX.Element {
  const { viewer, identities, teams } = useStudioSelector(
    (s) => ({ viewer: s.viewer, identities: s.identities, teams: s.teams }),
    shallowEqual,
  );
  const { createTeam, deleteTeam, addTeamMember, removeTeamMember } = useStudioActions();
  const { tc } = useI18n();
  const t = useSliceT(IDENTITY_MESSAGES);

  const [newName, setNewName] = useState('');
  const [newDesc, setNewDesc] = useState('');
  const [creating, setCreating] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selectedMemberByTeam, setSelectedMemberByTeam] = useState<Record<string, string>>({});
  const [deletingTeam, setDeletingTeam] = useState<StudioTeam | null>(null);
  const [deleteBusy, setDeleteBusy] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);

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
      [team.name, team.description, team.siteId, team.creatorAddress, ...team.members.map((m) => m.address)]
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
    const res = await createTeam({ name: cleanName, description: newDesc.trim() || undefined });
    setCreating(false);
    if (res.error) return setError(res.error);
    setNewName('');
    setNewDesc('');
  };

  const handleAddMember = async (teamId: string, address: string) => {
    setError(null);
    const res = await addTeamMember(teamId, address);
    if (res.error) setError(res.error);
  };

  const handleRemoveMember = async (teamId: string, address: string) => {
    setError(null);
    const res = await removeTeamMember(teamId, address);
    if (res.error) setError(res.error);
  };

  const handleConfirmDelete = async () => {
    if (!deletingTeam || deleteBusy) return;
    setDeleteBusy(true);
    setDeleteError(null);
    const res = await deleteTeam(deletingTeam.id);
    setDeleteBusy(false);
    if (res.error) setDeleteError(res.error);
    else setDeletingTeam(null);
  };

  return (
    <section className="cb-teams-section" data-testid="teams-section">
      <div className="cb-site-section-head">
        <h3 className="cb-site-section-title">{t('teamsHeading')}</h3>
        <Tag size="sm" type="cool-gray">{filteredTeams.length}</Tag>
      </div>

      <Layer>
        <form onSubmit={(e) => void handleCreateSubmit(e)} className="cb-teams-toolbar">
          <div className="cb-site-inline-field">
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
          <div className="cb-site-inline-field-wide">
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
          <Button type="submit" kind="primary" size="sm" renderIcon={Add} disabled={!newName.trim() || creating} data-testid="create-team-btn">
            {t('teamsCreateBtn').replace(/^\+\s*/, '')}
          </Button>
        </form>
      </Layer>

      {error && <InlineNotification kind="error" lowContrast hideCloseButton title={error} />}

      {filteredTeams.length > 0 ? (
        <ul className="cb-site-grid">
          {filteredTeams.map((team) => {
            const memberAddrSet = new Set(team.members.map((m) => parseIdentityAddress(m.address).canonical));
            const availableHumans = sameSiteHumans.filter((h) => !memberAddrSet.has(parseIdentityAddress(h.address).canonical));
            const stored = selectedMemberByTeam[team.id];
            const selectedAddr = availableHumans.some((h) => h.address === stored) ? (stored ?? '') : (availableHumans[0]?.address ?? '');

            return (
              <li key={team.id} className="cb-site-grid-item">
                <Tile className="cb-site-card" data-testid={`team-card-${team.id}`}>
                  <div className="cb-site-card-head">
                    <h4 className="cb-site-card-title">{team.name}</h4>
                    <Tag size="sm" type="cool-gray">{t('teamsMemberCount', { count: team.members.length })}</Tag>
                  </div>

                  {team.description && <div className="cb-site-card-subtitle">{team.description}</div>}

                  {team.members.length > 0 ? (
                    <div className="cb-site-tag-row">
                      {team.members.map((member) => {
                        const visible = formatVisibleAddress(member.address);
                        const aria = t('teamsRemoveMemberAria', { addr: visible });
                        return team.canManage ? (
                          <DismissibleTag
                            key={member.address}
                            size="sm"
                            type="blue"
                            text={`@${visible}`}
                            title={aria}
                            dismissTooltipLabel={aria}
                            onClose={() => void handleRemoveMember(team.id, member.address)}
                          />
                        ) : (
                          <Tag key={member.address} size="sm" type="cool-gray">@{visible}</Tag>
                        );
                      })}
                    </div>
                  ) : (
                    <div className="cb-modal-helper">{t('teamsNoMembers')}</div>
                  )}

                  {team.canManage && (
                    <div className="cb-site-divider">
                      <Layer>
                        <div className="cb-site-inline-form">
                          <div className="cb-site-inline-field">
                            <DropdownField
                              id={`cb-team-add-member-${team.id}`}
                              size="sm"
                              hideLabel
                              label={t('teamsAddMemberAria', { name: team.name })}
                              value={selectedAddr}
                              disabled={availableHumans.length === 0}
                              onChange={(value) => setSelectedMemberByTeam((prev) => ({ ...prev, [team.id]: value }))}
                              options={availableHumans.length > 0
                                ? availableHumans.map((h) => [h.address, `${h.displayName} (@${parseIdentityAddress(h.address).shortAtSite})`])
                                : [['', t('teamsAllHumansInTeam')]]}
                            />
                          </div>
                          <Button
                            kind="tertiary"
                            size="sm"
                            renderIcon={Add}
                            disabled={!selectedAddr || availableHumans.length === 0}
                            onClick={() => selectedAddr && void handleAddMember(team.id, selectedAddr)}
                          >
                            {t('teamsAddMemberBtn')}
                          </Button>
                        </div>
                      </Layer>

                      <div className="cb-site-card-footer-end">
                        <Button kind="danger--tertiary" size="sm" renderIcon={TrashCan} onClick={() => { setDeleteError(null); setDeletingTeam(team); }}>
                          {t('teamsDeleteBtn')}
                        </Button>
                      </div>
                    </div>
                  )}
                </Tile>
              </li>
            );
          })}
        </ul>
      ) : (
        <div className="cb-modal-helper">{normalizedQuery ? t('teamsNoMatch') : t('teamsEmpty')}</div>
      )}

      {deletingTeam && (
        <Modal
          open
          danger
          size="sm"
          modalHeading={t('teamsDeleteConfirmTitle')}
          primaryButtonText={t('teamsDeleteBtn')}
          secondaryButtonText={tc('cancel')}
          primaryButtonDisabled={deleteBusy}
          onRequestClose={() => { if (!deleteBusy) { setDeleteError(null); setDeletingTeam(null); } }}
          onRequestSubmit={() => void handleConfirmDelete()}
        >
          {deleteError && (
            <InlineNotification kind="error" lowContrast title={tc('errorTitle')} subtitle={deleteError} onCloseButtonClick={() => setDeleteError(null)} />
          )}
          <p className="cb-modal-helper">{t('teamsDeleteConfirmBody', { name: deletingTeam.name })}</p>
        </Modal>
      )}
    </section>
  );
});
