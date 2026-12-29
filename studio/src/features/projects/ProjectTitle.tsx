import { useState } from 'react';
import { createPortal } from 'react-dom';
import { InlineNotification, Modal, TextArea, TextInput } from '@carbon/react';
import { Add, Edit } from '@carbon/icons-react';
import { useStudioActions, useStudioSelector } from '../../api/studioContext';
import { FastIconButton } from '../../components/FastCarbon';
import { ProjectIconBadge, ProjectIconStylePicker } from '../../components/ProjectIcon';
import { StudioPageHeader } from '../../components/StudioPageHeader';
import { useI18n, useSliceT } from '../../i18n';
import { translateRoleLabel } from '../../i18n/common';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { PROJECT_DASHBOARD_MESSAGES } from '../../i18n/projectDashboardMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import type { Project, ProjectColorKey, ProjectIconKey } from '../../types/models';
import '../../styles/carbon-modal.scss';

type Field = 'name' | 'description' | 'icon';

export function ProjectTitle({ project }: { project: Project | null }) {
  const { tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const dashboard = useSliceT(PROJECT_DASHBOARD_MESSAGES);
  const shell = useSliceT(SHELL_MESSAGES);
  const { openNewThreadModal, renameProject, updateProjectDescription, updateProjectStyle } = useStudioActions();
  const getRole = useStudioSelector((s) => s.getProjectRole);
  const role = project && getRole(project);
  const [editing, setEditing] = useState<Field | null>(null);
  const [draft, setDraft] = useState('');
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const name = project?.name ?? shell('sidebarDefaultFolderName');
  const description = project ? prettifyPlainTextMentions(project.description) : shell('uncategorizedProjectSubtitle');
  const canTalk = role?.canTalk ?? true;
  const canEdit = project && role?.canManage;
  const label = (field: Field) => t(field === 'icon' ? 'projectCustomizeIconBtn' : field === 'name' ? 'projectRenameBtn' : 'projectDescEditBtn');

  function editButton(field: Field) {
    if (!project || !canEdit) return null;
    return (
      <FastIconButton kind="ghost" size="sm" label={label(field)} aria-haspopup="dialog"
        className="cb-project-edit" data-project-edit={field}
        onClick={() => {
          setSaveError(null);
          setDraft(field === 'icon' ? '' : project[field]);
          setEditing(field);
        }}>
        {field === 'icon' ? <ProjectIconBadge project={project} /> : <Edit size={16} />}
      </FastIconButton>
    );
  }

  function closeModal() {
    if (saving) return;
    setSaveError(null);
    setEditing(null);
  }

  async function save() {
    if (!canEdit || saving) return;
    if (editing === 'name' && !draft.trim()) return;
    if (editing !== 'name' && editing !== 'description') return;
    setSaving(true);
    setSaveError(null);
    const res = editing === 'name'
      ? await renameProject(project.id, draft)
      : await updateProjectDescription(project.id, draft);
    setSaving(false);
    if (res.error) {
      setSaveError(res.error);
      return;
    }
    setEditing(null);
  }

  async function handleSelectIcon(icon: ProjectIconKey) {
    if (!project) return;
    setSaveError(null);
    const res = await updateProjectStyle(project.id, { icon });
    if (res.error) setSaveError(res.error);
  }

  async function handleSelectColor(color: ProjectColorKey | null) {
    if (!project) return;
    setSaveError(null);
    const res = await updateProjectStyle(project.id, { color });
    if (res.error) setSaveError(res.error);
  }

  return (
    <>
      <StudioPageHeader
        title={<span className="cb-project-title">
          {project && (editButton('icon') ?? <ProjectIconBadge project={project} />)}
          <span>{name}</span>{editButton('name')}
        </span>}
        subtitle={(description || canEdit) && <span className="cb-project-description">
          {description || t('projectDescEmpty')}{editButton('description')}
        </span>}
        tags={[role ? { label: translateRoleLabel(role.roleLabel, tc), type: role.tagType }
          : { label: shell('uncategorizedScopeTag'), type: 'teal' }]}
        pageActions={[{
          key: 'new-thread', label: dashboard('newThread'), renderIcon: Add, disabled: !canTalk,
          title: canTalk ? shell(project ? 'projectNewThreadTitle' : 'sidebarNewUncategorizedThreadTitle') : shell('projectReadOnlyNotice'),
          onClick: () => openNewThreadModal(project?.id ?? null),
        }]}
      />
      {canEdit && editing && createPortal(
        <Modal open size="sm" modalHeading={label(editing)} passiveModal={editing === 'icon'}
          preventCloseOnClickOutside={saving}
          selectorPrimaryFocus={editing === 'icon' ? '[data-project-icon-opt][aria-pressed="true"]' : '[data-modal-primary-focus]'}
          primaryButtonText={tc('save')} secondaryButtonText={tc('cancel')} closeButtonLabel={tc('close')}
          primaryButtonDisabled={(editing === 'name' && !draft.trim()) || saving} onRequestClose={closeModal}
          onRequestSubmit={() => { void save(); }}>
          {saveError && (
            <InlineNotification
              kind="error"
              lowContrast
              title={tc('errorTitle')}
              subtitle={saveError}
              onCloseButtonClick={() => setSaveError(null)}
            />
          )}
          {editing === 'name' && <TextInput data-modal-primary-focus id="project-name-input" labelText={t('projectNameLabel')}
            value={draft} onChange={(e) => setDraft(e.target.value)} />}
          {editing === 'description' && <TextArea data-modal-primary-focus id="project-desc-input" labelText={t('projectDescTitle')}
            rows={4} placeholder={t('projectDescPlaceholder')} value={draft} onChange={(e) => setDraft(e.target.value)} />}
          {editing === 'icon' && <ProjectIconStylePicker dataPickerId={project.id} icon={project.icon} color={project.color}
            iconLabel={t('projectIconLabel')} colorLabel={t('projectColorLabel')} defaultColorLabel={t('projectColorDefault')}
            onSelectIcon={(icon) => { void handleSelectIcon(icon); }}
            onSelectColor={(color) => { void handleSelectColor(color); }} />}
        </Modal>, document.body,
      )}
    </>
  );
}
