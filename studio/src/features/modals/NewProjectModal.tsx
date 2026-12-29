import { memo, useMemo, useState } from 'react';
import { Checkbox, FormGroup, InlineNotification, Layer, Modal, Stack, TextArea, TextInput } from '@carbon/react';
import { DropdownField } from '../../components/DropdownField';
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
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const candidates = useMemo(() => identities.filter((id) => id.address !== viewer), [identities, viewer]);

  const handleSubmit = async () => {
    if (submitting) return;
    setSubmitting(true);
    setSubmitError(null);
    const res = await actions.createProject({
      name: name.trim() || t('newProjectDefaultName'),
      description: description.trim(),
      icon,
      color,
      initialMembers: Object.entries(memberPermissions).map(([address, permission]) => ({ address, permission })),
    });
    if (res.error) {
      setSubmitError(res.error);
      setSubmitting(false);
      return;
    }
    // Store already closes modal and navigates on success (both connected and local modes).
  };

  return (
    <Modal
      open preventCloseOnClickOutside={submitting}
      onRequestClose={() => { if (!submitting) actions.setNewProjectModalOpen(false); }}
      onRequestSubmit={() => { void handleSubmit(); }}
      primaryButtonDisabled={submitting}
      modalHeading={t('newProjectModalTitle')} primaryButtonText={t('newProjectSubmitBtn')} secondaryButtonText={tc('cancel')} size="md"
    >
      <Layer>
        <Stack gap={5}>
          {submitError && (
            <InlineNotification
              kind="error"
              lowContrast
              title={tc('errorTitle')}
              subtitle={submitError}
              onCloseButtonClick={() => setSubmitError(null)}
            />
          )}
          <TextInput
            data-modal-primary-focus id="cb-new-project-name" labelText={t('newProjectNameLabel')}
            placeholder={t('newProjectNamePlaceholder')} value={name} onChange={(e) => setName(e.target.value)}
            onKeyDown={(e) => { if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') { e.preventDefault(); void handleSubmit(); } }}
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
                          <DropdownField
                            id={`cb-new-project-perm-${idx}`} size="sm" hideLabel
                            label={t('newProjectMemberPermAria', { address: formatVisibleAddress(identity.address) })}
                            value={selectedPerm}
                            onChange={(value) => setMemberPermissions((p) => ({ ...p, [identity.address]: value }))}
                            options={[['admin', tc('permAdmin')], ['talk', tc('permTalk')], ['read', tc('permRead')]]}
                          />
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
