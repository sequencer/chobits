import { memo, useMemo, useState } from 'react';
import { Checkbox, FormGroup, Layer, Modal, Select, SelectItem, Stack, TextArea, TextInput } from '@carbon/react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { ProjectIconStylePicker } from '../../components/ProjectIcon';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { formatVisibleAddress } from '../../lib/identityPrettifier';
import type { ProjectColorKey, ProjectIconKey, ProjectPermission } from '../../types/models';
import './modals.scss';
import '../../styles/carbon-form-controls.scss';
import '../../styles/carbon-modal.scss';

const NewProjectModalBody = memo(function NewProjectModalBody() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const actions = useStudioActions();
  const { viewer, identities } = useStudioSelector((s) => ({ viewer: s.viewer, identities: s.identities }), shallowEqual);

  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [icon, setIcon] = useState<ProjectIconKey>('folder');
  const [color, setColor] = useState<ProjectColorKey | null>(null);
  const [memberPermissions, setMemberPermissions] = useState<Record<string, ProjectPermission>>({});
  const candidates = useMemo(() => identities.filter((id) => id.address !== viewer), [identities, viewer]);

  const handleSubmit = () => {
    const createdId = actions.createProject({
      name: name.trim() || t('newProjectDefaultName'),
      description: description.trim(),
      icon,
      color,
      initialMembers: Object.entries(memberPermissions).map(([address, permission]) => ({ address, permission })),
    });
    actions.setNewProjectModalOpen(false);
    if (createdId) actions.openProjectDashboard(createdId);
  };

  return (
    <Modal
      open onRequestClose={() => actions.setNewProjectModalOpen(false)} onRequestSubmit={handleSubmit}
      modalHeading={t('newProjectModalTitle')} primaryButtonText={t('newProjectSubmitBtn')} secondaryButtonText={tc('cancel')} size="md"
    >
      <Layer>
        <Stack gap={5}>
          <TextInput
            data-modal-primary-focus id="cb-new-project-name" labelText={t('newProjectNameLabel')}
            placeholder={t('newProjectNamePlaceholder')} value={name} onChange={(e) => setName(e.target.value)}
            onKeyDown={(e) => { if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') { e.preventDefault(); handleSubmit(); } }}
          />
          <TextArea
            id="cb-new-project-description" rows={2} labelText={`${t('newProjectDescLabel')} ${t('optionalTag')}`}
            placeholder={t('newProjectDescPlaceholder')} value={description} onChange={(e) => setDescription(e.target.value)}
          />
          <FormGroup legendText={t('sidebarCustomizeProjectTitle')}>
            <ProjectIconStylePicker
              dataPickerId="new-project" icon={icon} color={color}
              iconLabel={t('projectIconLabel')} colorLabel={t('projectColorLabel')} defaultColorLabel={t('projectColorDefault')}
              onSelectIcon={setIcon} onSelectColor={setColor}
            />
          </FormGroup>
          <FormGroup legendText={`${t('newProjectMembersLabel')} ${t('newProjectMembersHint')}`}>
            <div className="cb-member-checklist">
              <ul className="cb-member-list">
                {candidates.map((identity, idx) => {
                  const selectedPerm = memberPermissions[identity.address];
                  return (
                    <li key={identity.address} className="cb-member-row">
                      <Checkbox
                        id={`cb-new-project-member-${idx}`} checked={selectedPerm !== undefined}
                        onChange={() =>
                          setMemberPermissions((p) => {
                            const next = { ...p };
                            if (next[identity.address]) delete next[identity.address];
                            else next[identity.address] = 'talk';
                            return next;
                          })
                        }
                        labelText={
                          <span className="cb-member-check-label">
                            <Avatar address={identity.address} size="xs" disablePopover />
                            <IdentityBadge address={identity.address} disablePopover />
                          </span>
                        }
                      />
                      {selectedPerm !== undefined && (
                        <div className="cb-member-perm-select">
                          <Select
                            id={`cb-new-project-perm-${idx}`} size="sm" hideLabel
                            labelText={t('newProjectMemberPermAria', { address: formatVisibleAddress(identity.address) })}
                            value={selectedPerm}
                            onChange={(e) => setMemberPermissions((p) => ({ ...p, [identity.address]: e.target.value as ProjectPermission }))}
                          >
                            <SelectItem value="admin" text={tc('permAdmin')} />
                            <SelectItem value="talk" text={tc('permTalk')} />
                            <SelectItem value="read" text={tc('permRead')} />
                          </Select>
                        </div>
                      )}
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
});

export const NewProjectModal = memo(function NewProjectModal() {
  return useStudioSelector((s) => s.newProjectModalOpen) ? <NewProjectModalBody /> : null;
});
