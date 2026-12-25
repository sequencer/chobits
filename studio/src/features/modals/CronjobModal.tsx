import { memo, useId, useMemo, useState } from 'react';
import { InlineNotification, NumberInput, Select, SelectItem, TextArea, TextInput, Toggle } from '@carbon/react';
import { Tearsheet } from '@carbon/ibm-products';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useI18n, useSliceT } from '../../i18n';
import { CRONJOB_MESSAGES } from '../../i18n/cronjobMessages';
import type {
  Cronjob, CronjobModalState, CronjobPollCondition, CronjobTargetMode, CronjobTriggerKind, Identity, Thread,
} from '../../types/models';
import '../../styles/carbon-number-input.scss';
import '../../styles/carbon-tearsheet.scss';
import '../cronjobs/cronjobs.scss';
import './modals.scss';
import '../../lib/carbonSetup';
import '../../styles/carbon-form-controls.scss';


type CronMsgKey = keyof (typeof CRONJOB_MESSAGES)['en'];

const CRON_PRESETS: readonly [CronMsgKey, string][] = [
  ['presetEvery5Min', '*/5 * * * *'], ['presetEvery15Min', '*/15 * * * *'], ['presetHourly', '0 * * * *'],
  ['presetDaily9', '0 9 * * *'], ['presetWeekdays9', '0 9 * * MON-FRI'], ['presetWeeklyMon9', '0 9 * * MON'],
];
const TIMEZONE_OPTIONS = [
  'UTC', 'LOCAL', '-10:00', '-08:00', '-07:00', '-06:00', '-05:00', '-03:00',
  '+01:00', '+02:00', '+03:00', '+04:00', '+05:30', '+07:00', '+08:00', '+09:00', '+10:00', '+12:00',
];
const POLL_CONDITIONS: readonly [CronjobPollCondition, CronMsgKey][] = [
  ['on_change', 'condOnChange'], ['non_empty_2xx', 'condNonEmpty2xx'],
  ['contains', 'condContains'], ['json_match', 'condJsonMatch'],
];

interface CronForm {
  name: string; description: string; enabled: boolean; triggerKind: CronjobTriggerKind;
  cronExpr: string; timezone: string; intervalSecs: number; pollUrl: string;
  pollMethod: 'GET' | 'POST'; pollTimeoutSecs: number; pollCondition: CronjobPollCondition;
  pollFireOnInitial: boolean; pollMatchPattern: string; pollJsonPath: string;
  pollHeadersText: string; pollBody: string; targetMode: CronjobTargetMode;
  threadId: string; projectId: string; threadTitleTemplate: string; agentAddress: string; promptTemplate: string;
}

function detectBrowserOffsetTz(): string {
  const offsetMin = -new Date().getTimezoneOffset();
  if (!Number.isFinite(offsetMin) || offsetMin === 0) return 'UTC';
  const abs = Math.abs(offsetMin);
  return `${offsetMin >= 0 ? '+' : '-'}${String(Math.floor(abs / 60)).padStart(2, '0')}:${String(abs % 60).padStart(2, '0')}`;
}

function parseHeaderLines(raw: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const line of raw.split('\n')) {
    const trimmed = line.trim();
    const idx = trimmed.indexOf(':');
    if (idx > 0 && trimmed.slice(0, idx).trim()) out[trimmed.slice(0, idx).trim()] = trimmed.slice(idx + 1).trim();
  }
  return out;
}

function buildInitialForm(editJob: Cronjob | null, modalState: CronjobModalState, writableThreads: Thread[], siteAgents: Identity[]): CronForm {
  const defThreadId = modalState.defaultThreadId ?? writableThreads[0]?.id ?? '';
  const targetMode = editJob?.targetMode ?? (defThreadId ? 'existing_thread' : 'new_thread');
  const threadId = editJob ? (editJob.threadId ?? writableThreads[0]?.id ?? '') : defThreadId;
  const scopedDefaultAgent =
    targetMode === 'existing_thread'
      ? (siteAgents.find((ag) => !ag.originThreadId || ag.originThreadId === threadId)?.address ?? '')
      : '';
  return {
    name: editJob?.name ?? '', description: editJob?.description ?? '', enabled: editJob ? editJob.enabled : true,
    triggerKind: editJob?.triggerKind ?? modalState.defaultKind ?? 'cron',
    cronExpr: editJob?.cronExpr || '0 9 * * *', timezone: editJob ? editJob.timezone || 'UTC' : detectBrowserOffsetTz(),
    intervalSecs: editJob?.intervalSecs || 60, pollUrl: editJob?.pollUrl || '',
    pollMethod: editJob?.pollMethod === 'POST' ? 'POST' : 'GET', pollTimeoutSecs: editJob?.pollTimeoutSecs || 15,
    pollCondition: editJob?.pollCondition || 'on_change', pollFireOnInitial: Boolean(editJob?.pollFireOnInitial),
    pollMatchPattern: editJob?.pollMatchPattern || '', pollJsonPath: editJob?.pollJsonPath || '',
    pollHeadersText: editJob ? Object.entries(editJob.pollHeaders ?? {}).map(([k, v]) => `${k}: ${v}`).join('\n') : '',
    pollBody: editJob?.pollBody || '', targetMode,
    threadId,
    projectId: editJob?.projectId ?? '', threadTitleTemplate: editJob?.threadTitleTemplate || '',
    agentAddress: editJob ? (targetMode === 'new_thread' ? '' : (editJob.agentAddress ?? '')) : scopedDefaultAgent, promptTemplate: editJob?.promptTemplate ?? '',
  };
}

function SelectField({ id, label, value, onChange, options }: {
  id: string; label: string; value: string; onChange: (v: string) => void; options: readonly [string, string][];
}) {
  return (
    <Select id={id} labelText={label} value={value} onChange={(e) => onChange(e.target.value)}>
      {options.map(([v, text]) => <SelectItem key={v} value={v} text={text} />)}
    </Select>
  );
}

const CronjobModalBody = memo(function CronjobModalBody({ modalState }: { modalState: CronjobModalState }) {
  const uid = useId();
  const { tc } = useI18n();
  const t = useSliceT(CRONJOB_MESSAGES);
  const actions = useStudioActions();
  const { viewer, identities, getVisibleThreads, getVisibleProjects, getThreadAccess, canTalkInProject } = useStudioSelector(
    (s) => ({
      viewer: s.viewer, identities: s.identities, getVisibleThreads: s.getVisibleThreads,
      getVisibleProjects: s.getVisibleProjects, getThreadAccess: s.getThreadAccess, canTalkInProject: s.canTalkInProject,
    }),
    shallowEqual,
  );

  const editJob = modalState.editJob ?? null;
  const siteAgents = useMemo(() => {
    const viewerSite = viewer.split('@')[1]?.split('~')[0] ?? '';
    return identities.filter((id) => id.kind === 'agent' && !id.archived && (!viewerSite || id.site === viewerSite));
  }, [identities, viewer]);
  const writableThreads = useMemo(
    () => getVisibleThreads().filter((th) => th.status === 'open' && getThreadAccess(th).canTalk),
    [getThreadAccess, getVisibleThreads],
  );
  const writableProjects = useMemo(
    () => getVisibleProjects().filter((p) => canTalkInProject(p)),
    [canTalkInProject, getVisibleProjects],
  );

  const [form, setForm] = useState<CronForm>(() => buildInitialForm(editJob, modalState, writableThreads, siteAgents));
  const threadAgents = useMemo(() => {
    if (form.targetMode !== 'existing_thread') return [];
    return siteAgents.filter((id) => !id.originThreadId || id.originThreadId === form.threadId);
  }, [form.targetMode, form.threadId, siteAgents]);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const patch = (next: Partial<CronForm>) => setForm((p) => ({ ...p, ...next }));
  const textField = (suffix: string, field: keyof CronForm, labelKey: CronMsgKey, phKey: CronMsgKey, focus?: boolean) => (
    <TextInput
      id={`${uid}-${suffix}`} data-modal-primary-focus={focus || undefined}
      labelText={t(labelKey)} placeholder={t(phKey)} value={String(form[field])}
      onChange={(e) => patch({ [field]: e.target.value } as Partial<CronForm>)}
    />
  );

  const timezoneChoices = useMemo(() => (TIMEZONE_OPTIONS.includes(form.timezone) ? TIMEZONE_OPTIONS : [form.timezone, ...TIMEZONE_OPTIONS]), [form.timezone]);
  const matchedPreset = useMemo(() => CRON_PRESETS.find(([, expr]) => expr === form.cronExpr.trim())?.[1] ?? '__custom__', [form.cronExpr]);

  const handleSubmit = async () => {
    setError(null); setSubmitting(true);
    const { pollHeadersText, ...rest } = form;
    const payload = {
      ...rest, name: form.name.trim(), description: form.description.trim(),
      cronExpr: form.triggerKind === 'cron' ? form.cronExpr.trim() : '',
      intervalSecs: Math.max(5, Math.round(form.intervalSecs || 60)),
      threadId: form.targetMode === 'existing_thread' ? form.threadId || null : null,
      projectId: form.targetMode === 'new_thread' ? form.projectId || null : null,
      threadTitleTemplate: form.threadTitleTemplate.trim(), agentAddress: form.agentAddress || null,
      promptTemplate: form.promptTemplate.trim(), pollUrl: form.triggerKind === 'url_poll' ? form.pollUrl.trim() : '',
      pollHeaders: parseHeaderLines(pollHeadersText),
      pollTimeoutSecs: Math.max(1, Math.min(120, Math.round(form.pollTimeoutSecs || 15))),
      pollJsonPath: form.pollJsonPath.trim(),
    };
    const res = editJob ? await actions.updateCronjob(editJob.id, payload) : await actions.createCronjob(payload);
    setSubmitting(false);
    if (res.error) setError(res.error);
    else actions.closeCronjobModal();
  };

  return (
    <Tearsheet
      open onClose={actions.closeCronjobModal} hasCloseIcon closeIconDescription={tc('close')}
      label={t('modalLabel')} title={editJob ? t('modalEditTitle') : t('modalCreateTitle')}
      actions={[
        { kind: 'secondary', label: t('modalCancelBtn'), onClick: actions.closeCronjobModal },
        {
          kind: 'primary', label: editJob ? t('modalSaveSubmitBtn') : t('modalCreateSubmitBtn'), loading: submitting,
          disabled: submitting || !form.name.trim() || !form.promptTemplate.trim() || (form.triggerKind === 'url_poll' && !form.pollUrl.trim()) || (form.targetMode === 'existing_thread' && !form.threadId),
          onClick: () => void handleSubmit(),
        },
      ]}
    >
      <div className="cb-cron-modal-body">
        {error && <InlineNotification kind="error" lowContrast hideCloseButton title={tc('errorTitle')} subtitle={error} />}

        <div className="cb-cron-modal-section">
          <div className="cb-cron-modal-row">
            {textField('name', 'name', 'fieldNameLabel', 'fieldNamePlaceholder', true)}
            {textField('desc', 'description', 'fieldDescLabel', 'fieldDescPlaceholder')}
          </div>
          <Toggle id={`${uid}-enabled`} size="sm" labelText={t('fieldEnabledLabel')} labelA={t('statusPaused')} labelB={tc('enabled')} toggled={form.enabled} onToggle={(enabled) => patch({ enabled })} />
        </div>

        <div className="cb-cron-modal-section">
          <h3 className="cb-cron-modal-section-title">{t('sectionScheduleTitle')}</h3>
          <SelectField id={`${uid}-trigger-kind`} label={t('fieldTriggerKindLabel')} value={form.triggerKind} onChange={(v) => patch({ triggerKind: v as CronjobTriggerKind })} options={[['cron', t('triggerKindCronOption')], ['url_poll', t('triggerKindUrlPollOption')]]} />

          {form.triggerKind === 'cron' ? (
            <div className="cb-cron-modal-row">
              <SelectField id={`${uid}-cron-preset`} label={t('fieldCronPresetLabel')} value={matchedPreset} onChange={(v) => v !== '__custom__' && patch({ cronExpr: v })} options={[...CRON_PRESETS.map(([k, expr]): [string, string] => [expr, t(k)]), ['__custom__', t('presetCustom')]]} />
              {textField('cron-expr', 'cronExpr', 'fieldCronExprLabel', 'fieldCronExprPlaceholder')}
              <SelectField id={`${uid}-timezone`} label={t('fieldTimezoneLabel')} value={form.timezone} onChange={(timezone) => patch({ timezone })} options={timezoneChoices.map((tz) => [tz, tz])} />
            </div>
          ) : (
            <>
              <div className="cb-cron-modal-row">
                {textField('poll-url', 'pollUrl', 'fieldPollUrlLabel', 'fieldPollUrlPlaceholder')}
                <SelectField id={`${uid}-poll-method`} label={t('fieldPollMethodLabel')} value={form.pollMethod} onChange={(v) => patch({ pollMethod: v === 'POST' ? 'POST' : 'GET' })} options={[['GET', 'GET'], ['POST', 'POST']]} />
              </div>
              <div className="cb-cron-modal-row">
                <NumberInput id={`${uid}-interval-secs`} label={t('fieldIntervalSecsLabel')} min={5} max={2592000} step={15} value={form.intervalSecs} onChange={(_e, s) => Number.isFinite(Number(s.value)) && patch({ intervalSecs: Number(s.value) })} />
                <NumberInput id={`${uid}-poll-timeout`} label={t('fieldPollTimeoutLabel')} min={1} max={120} step={5} value={form.pollTimeoutSecs} onChange={(_e, s) => Number.isFinite(Number(s.value)) && patch({ pollTimeoutSecs: Number(s.value) })} />
                <SelectField id={`${uid}-poll-cond`} label={t('fieldPollConditionLabel')} value={form.pollCondition} onChange={(v) => patch({ pollCondition: v as CronjobPollCondition })} options={POLL_CONDITIONS.map(([v, k]) => [v, t(k)])} />
              </div>
              {form.pollCondition === 'on_change' && (
                <Toggle id={`${uid}-fire-initial`} size="sm" labelText={t('fieldFireOnInitialLabel')} labelA={tc('no')} labelB={tc('yes')} toggled={form.pollFireOnInitial} onToggle={(pollFireOnInitial) => patch({ pollFireOnInitial })} />
              )}
              {form.pollCondition === 'contains' && textField('match-contains', 'pollMatchPattern', 'fieldMatchPatternLabel', 'fieldMatchPatternPlaceholderContains')}
              {form.pollCondition === 'json_match' && (
                <div className="cb-cron-modal-row">
                  {textField('json-path', 'pollJsonPath', 'fieldJsonPathLabel', 'fieldJsonPathPlaceholder')}
                  {textField('match-json', 'pollMatchPattern', 'fieldMatchPatternLabel', 'fieldMatchPatternPlaceholderJson')}
                </div>
              )}
              <TextArea id={`${uid}-poll-headers`} rows={2} labelText={t('fieldPollHeadersLabel')} placeholder={t('fieldPollHeadersPlaceholder')} value={form.pollHeadersText} onChange={(e) => patch({ pollHeadersText: e.target.value })} />
              {form.pollMethod === 'POST' && <TextArea id={`${uid}-poll-body`} rows={2} labelText={t('fieldPollBodyLabel')} placeholder={t('fieldPollBodyPlaceholder')} value={form.pollBody} onChange={(e) => patch({ pollBody: e.target.value })} />}
            </>
          )}
        </div>

        <div className="cb-cron-modal-section">
          <h3 className="cb-cron-modal-section-title">{t('sectionTargetTitle')}</h3>
          <div className="cb-cron-modal-row">
            <SelectField
              id={`${uid}-target-mode`}
              label={t('fieldTargetModeLabel')}
              value={form.targetMode}
              onChange={(v) => {
                const nextMode = v as CronjobTargetMode;
                patch({ targetMode: nextMode, ...(nextMode === 'new_thread' ? { agentAddress: '' } : {}) });
              }}
              options={[['existing_thread', t('targetModeExistingOption')], ['new_thread', t('targetModeNewOption')]]}
            />
            {form.targetMode === 'existing_thread' && (
              <SelectField
                id={`${uid}-target-agent`}
                label={t('fieldTargetAgentLabel')}
                value={form.agentAddress}
                onChange={(agentAddress) => patch({ agentAddress })}
                options={[['', t('fieldTargetAgentAutoMention')], ...threadAgents.map((ag): [string, string] => [ag.address, `@${ag.name}@${ag.site}${ag.harness ? ` (${ag.harness})` : ''}`])]}
              />
            )}
          </div>

          {form.targetMode === 'existing_thread' ? (
            writableThreads.length > 0
              ? (
                <SelectField
                  id={`${uid}-target-thread`}
                  label={t('fieldTargetThreadLabel')}
                  value={form.threadId}
                  onChange={(threadId) => {
                    const keepAgent = siteAgents.some((ag) => ag.address === form.agentAddress && (!ag.originThreadId || ag.originThreadId === threadId));
                    patch({ threadId, ...(keepAgent ? {} : { agentAddress: '' }) });
                  }}
                  options={writableThreads.map((th) => [th.id, `#${th.iid} · ${th.title}`])}
                />
              )
              : <InlineNotification kind="warning" lowContrast hideCloseButton title={t('fieldTargetThreadEmpty')} />
          ) : (
            <div className="cb-cron-modal-row">
              <SelectField id={`${uid}-target-project`} label={t('fieldTargetProjectLabel')} value={form.projectId} onChange={(projectId) => patch({ projectId })} options={[['', t('fieldTargetProjectNone')], ...writableProjects.map((p): [string, string] => [p.id, p.name])]} />
              {textField('thread-title-tpl', 'threadTitleTemplate', 'fieldThreadTitleTemplateLabel', 'fieldThreadTitleTemplatePlaceholder')}
            </div>
          )}

          <TextArea
            id={`${uid}-prompt-template`} rows={5} labelText={t('fieldPromptTemplateLabel')}
            helperText={t(form.triggerKind === 'url_poll' ? 'templateVarsHintPoll' : 'templateVarsHintCron')}
            placeholder={t(form.triggerKind === 'url_poll' ? 'fieldPromptTemplatePlaceholderPoll' : 'fieldPromptTemplatePlaceholderCron')}
            value={form.promptTemplate} onChange={(e) => patch({ promptTemplate: e.target.value })}
          />
        </div>
      </div>
    </Tearsheet>
  );
});

export const CronjobModal = memo(function CronjobModal() {
  const modalState = useStudioSelector((s) => s.cronjobModalState);
  return modalState?.open ? (
    <CronjobModalBody
      key={`${modalState.editJob?.id ?? 'new'}:${modalState.defaultKind ?? ''}:${modalState.defaultThreadId ?? ''}`}
      modalState={modalState}
    />
  ) : null;
});
