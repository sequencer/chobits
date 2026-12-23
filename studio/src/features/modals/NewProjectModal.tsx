import { useEffect, useState } from 'react';
import {
  Checkbox,
  FormGroup,
  Layer,
  Modal,
  Select,
  SelectItem,
  Stack,
  TextArea,
  TextInput,
} from '@carbon/react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { ProjectIconStylePicker } from '../../components/ProjectIcon';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { formatVisibleAddress } from '../../lib/identityPrettifier';
import type {
  ProjectColorKey,
  ProjectIconKey,
  ProjectPermission,
} from '../../types/models';
import './modals.scss';

export function NewProjectModal() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    viewer,
    identities,
    newProjectModalOpen,
    setNewProjectModalOpen,
    createProject,
    openProjectDashboard,
  } = useStudio();

  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [icon, setIcon] = useState<ProjectIconKey>('folder');
  const [color, setColor] = useState<ProjectColorKey | null>(null);
  const [memberPermissions, setMemberPermissions] = useState<
    Record<string, ProjectPermission>
  >({});

  useEffect(() => {
    if (!newProjectModalOpen) return;
    setName('');
    setDescription('');
    setIcon('folder');
    setColor(null);
    setMemberPermissions({});
  }, [newProjectModalOpen]);

  if (!newProjectModalOpen) return null;

  const candidateIdentities = identities.filter((id) => id.address !== viewer);

  const toggleMember = (address: string) => {
    setMemberPermissions((prev) => {
      const next = { ...prev };
      if (next[address]) {
        delete next[address];
      } else {
        next[address] = 'talk';
      }
      return next;
    });
  };

  const setPermission = (address: string, permission: ProjectPermission) => {
    setMemberPermissions((prev) => ({
      ...prev,
      [address]: permission,
    }));
  };

  const handleSubmit = () => {
    const trimmedName = name.trim() || t('newProjectDefaultName');
    const initialMembers = Object.entries(memberPermissions).map(
      ([address, permission]) => ({
        address,
        permission,
      }),
    );

    const createdId = createProject({
      name: trimmedName,
      description: description.trim(),
      icon,
      color,
      initialMembers,
    });

    setNewProjectModalOpen(false);
    if (createdId) {
      openProjectDashboard(createdId);
    }
  };

  return (
    <Modal
      open={newProjectModalOpen}
      onRequestClose={() => setNewProjectModalOpen(false)}
      onRequestSubmit={handleSubmit}
      modalHeading={t('newProjectModalTitle')}
      primaryButtonText={t('newProjectSubmitBtn')}
      secondaryButtonText={tc('cancel')}
      size="md"
    >
      <Layer>
        <Stack gap={5}>
          <TextInput
            data-modal-primary-focus
            id="cb-new-project-name"
            labelText={t('newProjectNameLabel')}
            placeholder={t('newProjectNamePlaceholder')}
            value={name}
            onChange={(e) => setName(e.target.value)}
            onKeyDown={(e) => {
              if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
                e.preventDefault();
                handleSubmit();
              }
            }}
          />

          <TextArea
            id="cb-new-project-description"
            rows={2}
            labelText={`${t('newProjectDescLabel')} ${t('optionalTag')}`}
            placeholder={t('newProjectDescPlaceholder')}
            value={description}
            onChange={(e) => setDescription(e.target.value)}
          />

          <FormGroup legendText={t('sidebarCustomizeProjectTitle')}>
            <ProjectIconStylePicker
              dataPickerId="new-project"
              icon={icon}
              color={color}
              iconLabel={t('projectIconLabel')}
              colorLabel={t('projectColorLabel')}
              defaultColorLabel={t('projectColorDefault')}
              onSelectIcon={setIcon}
              onSelectColor={setColor}
            />
          </FormGroup>

          <FormGroup
            legendText={`${t('newProjectMembersLabel')} ${t('newProjectMembersHint')}`}
          >
            <div className="cb-member-checklist">
              <ul className="cb-member-list">
                {candidateIdentities.map((identity, idx) => {
                  const selectedPerm = memberPermissions[identity.address];
                  const isSelected = selectedPerm !== undefined;

                  return (
                    <li key={identity.address} className="cb-member-row">
                      <Checkbox
                        id={`cb-new-project-member-${idx}`}
                        checked={isSelected}
                        onChange={() => toggleMember(identity.address)}
                        labelText={
                          <span className="cb-member-check-label">
                            <Avatar address={identity.address} size="xs" disablePopover />
                            <IdentityBadge address={identity.address} disablePopover />
                          </span>
                        }
                      />

                      {isSelected ? (
                        <div className="cb-member-perm-select">
                          <Select
                            id={`cb-new-project-perm-${idx}`}
                            size="sm"
                            hideLabel
                            labelText={t('newProjectMemberPermAria', {
                              address: formatVisibleAddress(identity.address),
                            })}
                            value={selectedPerm}
                            onChange={(e) =>
                              setPermission(
                                identity.address,
                                e.target.value as ProjectPermission,
                              )
                            }
                          >
                            <SelectItem value="admin" text={tc('permAdmin')} />
                            <SelectItem value="talk" text={tc('permTalk')} />
                            <SelectItem value="read" text={tc('permRead')} />
                          </Select>
                        </div>
                      ) : null}
                    </li>
                  );
                })}
              </ul>
            </div>
          </FormGroup>
        </Stack>
      </Layer>
    </Modal>
  );
}
