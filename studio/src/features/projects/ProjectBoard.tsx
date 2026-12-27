import { useId, useState } from 'react';
import { createPortal } from 'react-dom';
import { InlineNotification, Modal, Tile, preview__IconIndicator as IconIndicator } from '@carbon/react';
import { DropdownField } from '../../components/DropdownField';
import { Draggable, Edit } from '@carbon/icons-react';
import { useStudioActions, useStudioSelector } from '../../api/studioContext';
import { projectPlanOwners } from '../../api/studioPermissions';
import { Avatar } from '../../components/Avatar';
import { FastIconButton as IconButton, FastTag as Tag } from '../../components/FastCarbon';
import { useI18n, useSliceT } from '../../i18n';
import { PROJECT_BOARD_MESSAGES } from '../../i18n/projectBoardMessages';
import { PROJECT_DASHBOARD_MESSAGES } from '../../i18n/projectDashboardMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { formatVisibleAddress } from '../../lib/identityPrettifier';
import { isRemoteThread } from '../../lib/studioRouter';
import { PLAN_PRIORITIES, PLAN_STAGES, type Project, type Thread, type ThreadPlan } from '../../types/models';
import { navigate, projectThreadUrl } from './projectLinks';
import { useProjectThreads } from './useProjectThreads';
import '../../styles/carbon-form-controls.scss';
import '../../styles/carbon-modal.scss';
import './projectBoard.scss';

const DEFAULT_PLAN: ThreadPlan = { stage: 'backlog', priority: 'none', owner: null };
const PRIORITY_TAG = { low: 'cool-gray', medium: 'blue', high: 'magenta' };
type Stage = ThreadPlan['stage'];

export function ProjectBoard({ threads, project }: { threads: Thread[]; project: Project }) {
  const id = useId();
  const { tc } = useI18n();
  const t = useSliceT(PROJECT_BOARD_MESSAGES);
  const dashboard = useSliceT(PROJECT_DASHBOARD_MESSAGES);
  const shell = useSliceT(SHELL_MESSAGES);
  const { openThread, updateThreadPlan } = useStudioActions();
  const canEdit = useStudioSelector((s) => s.canManageProject(project));
  const getIdentity = useStudioSelector((s) => s.getIdentity);
  const rows = useProjectThreads(threads);
  const open = rows.filter(({ thread }) => thread.projectId === project.id && thread.status === 'open' && !isRemoteThread(thread));
  const [editor, setEditor] = useState<{ threadId: string; plan: ThreadPlan } | null>(null);
  const [dragging, setDragging] = useState<string | null>(null);
  const [target, setTarget] = useState<Stage | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const [announcement, setAnnouncement] = useState('');
  const editing = canEdit && editor && open.find(({ thread }) => thread.id === editor.threadId)?.thread;
  const dragged = canEdit && dragging && open.find(({ thread }) => thread.id === dragging)?.thread;
  const editId = (thread: Thread) => `${id}-plan-${thread.id}`;

  function closeEditor(thread: Thread) {
    setEditor(null);
    setError('');
    // A move remounts the launcher in a different column.
    requestAnimationFrame(() => document.getElementById(editId(thread))?.focus());
  }

  async function save(thread: Thread, plan: ThreadPlan) {
    if (saving || !canEdit) return;
    setSaving(true);
    setError('');
    const result = await updateThreadPlan(project.id, thread.id, plan);
    setSaving(false);
    if (result.error) {
      setError(result.error);
      return;
    }
    setAnnouncement(t('saved', { iid: thread.iid, stage: t(plan.stage) }));
    if (editing) closeEditor(thread);
  }

  function endDrag() {
    setDragging(null);
    setTarget(null);
  }

  const failure = error && (
    <InlineNotification kind="error" lowContrast title={t('failed')} subtitle={error}
      aria-label={tc('close')} statusIconDescription={tc('errorTitle')} onCloseButtonClick={() => setError('')} />
  );

  return (
    <section className="cb-project-board" aria-labelledby={id}>
      <h2 id={id}>{t('heading')}</h2>
      <p className="cb-board-guidance">{t(canEdit ? 'guidance' : 'readOnly')}</p>
      <span role="status" className="cb-board-announcement">{saving ? t('saving') : announcement}</span>
      {!editing && failure}
      <div className="cb-board-stages" aria-busy={saving}>
        {PLAN_STAGES.map((stage) => {
          const cards = open.filter(({ thread }) => (thread.plan ?? DEFAULT_PLAN).stage === stage)
            .sort((a, b) => PLAN_PRIORITIES.indexOf((b.thread.plan ?? DEFAULT_PLAN).priority)
              - PLAN_PRIORITIES.indexOf((a.thread.plan ?? DEFAULT_PLAN).priority));
          const canDrop = dragged && stage !== (dragged.plan ?? DEFAULT_PLAN).stage;
          return (
            <section key={stage} data-stage={stage} aria-labelledby={`${id}-${stage}`}
              className={`cb-board-stage${target === stage ? ' is-target' : ''}`}
              onDragOver={(event) => {
                if (!canDrop) return;
                event.preventDefault();
                event.dataTransfer.dropEffect = 'move';
                setTarget(stage);
              }}
              onDragLeave={(event) => {
                if (!(event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget))) setTarget(null);
              }}
              onDrop={(event) => {
                if (!canDrop || !dragged) return;
                event.preventDefault();
                endDrag();
                void save(dragged, { ...(dragged.plan ?? DEFAULT_PLAN), stage });
              }}>
              <h3 id={`${id}-${stage}`}>{t(stage)}<Tag size="sm" type="cool-gray">{cards.length}</Tag></h3>
              {!cards.length && <p className="cb-board-empty">{t('empty')}</p>}
              {cards.map(({ thread, pending, running, unread }) => {
                const plan = thread.plan ?? DEFAULT_PLAN;
                return (
                  <Tile key={thread.id} className="cb-board-card" data-thread-id={thread.id}
                    draggable={canEdit && !saving}
                    onDragStart={(event) => {
                      if (!canEdit || saving) { event.preventDefault(); return; }
                      event.dataTransfer.effectAllowed = 'move';
                      event.dataTransfer.setData('application/x-chobits-thread', thread.id);
                      setDragging(thread.id);
                    }}
                    onDragEnd={endDrag}>
                    <div className="cb-board-card-heading">
                      <div className="cb-board-meta">
                        {canEdit && <Draggable aria-hidden="true" size={16} />}
                        <span className="cb-mono-meta">#{thread.iid}</span>
                        {plan.priority !== 'none' && <Tag type={PRIORITY_TAG[plan.priority]} size="sm">{t(plan.priority)}</Tag>}
                      </div>
                      {canEdit && (
                        <IconButton id={editId(thread)} kind="ghost" size="sm" className="cb-board-edit"
                          label={t('edit', { iid: thread.iid })} aria-haspopup="dialog" disabled={saving}
                          onClick={() => { setError(''); setEditor({ threadId: thread.id, plan }); }}>
                          <Edit size={16} />
                        </IconButton>
                      )}
                    </div>
                    <h4>
                      <a className="cb-board-title" draggable={false} href={projectThreadUrl(thread)}
                        onClick={(event) => navigate(event, () => openThread(thread.id))}>
                        {thread.title}
                      </a>
                    </h4>
                    <div className="cb-board-meta">
                      {running > 0 && <IconIndicator kind="in-progress" label={shell('projectRunningCount', { count: running })} />}
                      {pending > 0 && <IconIndicator kind="pending" label={dashboard('pending', { count: pending })} />}
                      {!pending && !running && <IconIndicator kind="normal" label={tc('statusOpen')} />}
                      {unread > 0 && <Tag type="blue" size="sm">{dashboard('unreadCount', { count: unread })}</Tag>}
                    </div>
                    <div className="cb-board-owner">
                      {plan.owner ? (
                        <>
                          <Avatar size="xs" address={plan.owner} disablePopover alt={t('owner')} />
                          <span>{formatVisibleAddress(plan.owner)}</span>
                        </>
                      ) : t('unassigned')}
                    </div>
                  </Tile>
                );
              })}
            </section>
          );
        })}
      </div>
      {editing && editor && createPortal(
        <Modal open size="sm" selectorPrimaryFocus='[role="combobox"]' modalHeading={t('edit', { iid: editing.iid })}
          primaryButtonText={saving ? t('saving') : tc('save')} primaryButtonDisabled={saving}
          secondaryButtonText={tc('cancel')} closeButtonLabel={tc('close')}
          onRequestClose={() => { if (!saving) closeEditor(editing); }}
          onRequestSubmit={() => void save(editing, editor.plan)}>
          <div className="cb-board-fields">
            <p>{editing.title}</p>
            <DropdownField id={`${id}-stage`} label={t('stage')} value={editor.plan.stage}
              disabled={saving} onChange={(value) => setEditor({ ...editor, plan: { ...editor.plan, stage: value } })}
              options={PLAN_STAGES.map((stage) => [stage, t(stage)])}
            />
            <DropdownField id={`${id}-priority`} label={t('priority')} value={editor.plan.priority}
              disabled={saving} onChange={(value) => setEditor({ ...editor, plan: { ...editor.plan, priority: value } })}
              options={PLAN_PRIORITIES.map((priority) => [priority, t(priority)])}
            />
            <DropdownField id={`${id}-owner`} label={t('owner')} helperText={t('ownerHint')} value={editor.plan.owner ?? ''}
              disabled={saving} onChange={(value) => setEditor({ ...editor, plan: { ...editor.plan, owner: value || null } })}
              options={[
                ['', t('unassigned')],
                ...projectPlanOwners(project, getIdentity).map((address): [string, string] => [address, formatVisibleAddress(address)]),
              ]}
            />
            {failure}
          </div>
        </Modal>,
        document.body,
      )}
    </section>
  );
}
