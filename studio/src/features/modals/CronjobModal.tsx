import { useEffect, useId, useMemo, useState } from 'react';
import {
  InlineNotification,
  NumberInput,
  Select,
  SelectItem,
  TextArea,
  TextInput,
  Toggle,
} from '@carbon/react';
import { Tearsheet } from '@carbon/ibm-products';
import { useStudio } from '../../api/studioContext';
import { useI18n, useSliceT } from '../../i18n';
import { CRONJOB_MESSAGES } from '../../i18n/cronjobMessages';
import type {
  CronjobPollCondition,
  CronjobTargetMode,
  CronjobTriggerKind,
} from '../../types/models';
import '../cronjobs/cronjobs.scss';
import './modals.scss';

const CRON_PRESETS: { key: string; expr: string }[] = [
  { key: 'presetEvery5Min', expr: '*/5 * * * *' },
  { key: 'presetEvery15Min', expr: '*/15 * * * *' },
  { key: 'presetHourly', expr: '0 * * * *' },
  { key: 'presetDaily9', expr: '0 9 * * *' },
  { key: 'presetWeekdays9', expr: '0 9 * * MON-FRI' },
  { key: 'presetWeeklyMon9', expr: '0 9 * * MON' },
];

const TIMEZONE_OPTIONS = [
  'UTC',
  'LOCAL',
  '-10:00',
  '-08:00',
  '-07:00',
  '-06:00',
  '-05:00',
  '-03:00',
  '+01:00',
  '+02:00',
  '+03:00',
  '+04:00',
  '+05:30',
  '+07:00',
  '+08:00',
  '+09:00',
  '+10:00',
  '+12:00',
];

function detectBrowserOffsetTz(): string {
  const offsetMin = -new Date().getTimezoneOffset();
  if (!Number.isFinite(offsetMin) || offsetMin === 0) return 'UTC';
  const sign = offsetMin >= 0 ? '+' : '-';
  const abs = Math.abs(offsetMin);
  const hh = String(Math.floor(abs / 60)).padStart(2, '0');
  const mm = String(abs % 60).padStart(2, '0');
  return `${sign}${hh}:${mm}`;
}

function serializeHeaderLines(headers: Record<string, string>): string {
  return Object.entries(headers)
    .map(([k, v]) => `${k}: ${v}`)
    .join('\n');
}

function parseHeaderLines(raw: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const line of raw.split('\n')) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const idx = trimmed.indexOf(':');
    if (idx <= 0) continue;
    const key = trimmed.slice(0, idx).trim();
    const val = trimmed.slice(idx + 1).trim();
    if (key) {
      out[key] = val;
    }
  }
  return out;
}

export function CronjobModal() {
  const uid = useId();
  const { tc } = useI18n();
  const t = useSliceT(CRONJOB_MESSAGES);
  const {
    viewer,
    identities,
    cronjobModalState,
    closeCronjobModal,
    createCronjob,
    updateCronjob,
    getVisibleThreads,
    getVisibleProjects,
    getThreadAccess,
    canManageProject,
  } = useStudio();

  const editJob = cronjobModalState?.editJob ?? null;
  const isOpen = Boolean(cronjobModalState?.open);

  const siteAgents = useMemo(() => {
    const viewerSite = viewer.split('@')[1]?.split('~')[0] ?? '';
    return identities.filter(
      (id) => id.kind === 'agent' && !id.archived && (!viewerSite || id.site === viewerSite),
    );
  }, [identities, viewer]);

  const writableThreads = useMemo(
    () =>
      getVisibleThreads().filter(
        (th) => th.status === 'open' && getThreadAccess(th).canTalk,
      ),
    [getThreadAccess, getVisibleThreads],
  );

  const writableProjects = useMemo(
    () =>
      getVisibleProjects().filter(
        (proj) =>
          proj.creator === viewer ||
          canManageProject(proj) ||
          proj.members.some(
            (m) => m.address === viewer && (m.permission === 'talk' || m.permission === 'admin'),
          ),
      ),
    [canManageProject, getVisibleProjects, viewer],
  );

  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [enabled, setEnabled] = useState(true);
  const [triggerKind, setTriggerKind] = useState<CronjobTriggerKind>('cron');
  const [cronExpr, setCronExpr] = useState('0 9 * * *');
  const [timezone, setTimezone] = useState(() => detectBrowserOffsetTz());
  const [intervalSecs, setIntervalSecs] = useState(60);

  const [pollUrl, setPollUrl] = useState('');
  const [pollMethod, setPollMethod] = useState<'GET' | 'POST'>('GET');
  const [pollTimeoutSecs, setPollTimeoutSecs] = useState(15);
  const [pollCondition, setPollCondition] = useState<CronjobPollCondition>('on_change');
  const [pollFireOnInitial, setPollFireOnInitial] = useState(false);
  const [pollMatchPattern, setPollMatchPattern] = useState('');
  const [pollJsonPath, setPollJsonPath] = useState('');
  const [pollHeadersText, setPollHeadersText] = useState('');
  const [pollBody, setPollBody] = useState('');

  const [targetMode, setTargetMode] = useState<CronjobTargetMode>('existing_thread');
  const [threadId, setThreadId] = useState('');
  const [projectId, setProjectId] = useState('');
  const [threadTitleTemplate, setThreadTitleTemplate] = useState('');
  const [agentAddress, setAgentAddress] = useState('');
  const [promptTemplate, setPromptTemplate] = useState('');

  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!isOpen) return;
    setError(null);
    setSubmitting(false);

    if (editJob) {
      setName(editJob.name);
      setDescription(editJob.description);
      setEnabled(editJob.enabled);
      setTriggerKind(editJob.triggerKind);
      setCronExpr(editJob.cronExpr || '0 9 * * *');
      setTimezone(editJob.timezone || 'UTC');
      setIntervalSecs(editJob.intervalSecs || 60);
      setPollUrl(editJob.pollUrl || '');
      setPollMethod(editJob.pollMethod === 'POST' ? 'POST' : 'GET');
      setPollTimeoutSecs(editJob.pollTimeoutSecs || 15);
      setPollCondition(editJob.pollCondition || 'on_change');
      setPollFireOnInitial(Boolean(editJob.pollFireOnInitial));
      setPollMatchPattern(editJob.pollMatchPattern || '');
      setPollJsonPath(editJob.pollJsonPath || '');
      setPollHeadersText(serializeHeaderLines(editJob.pollHeaders ?? {}));
      setPollBody(editJob.pollBody || '');
      setTargetMode(editJob.targetMode);
      setThreadId(editJob.threadId ?? writableThreads[0]?.id ?? '');
      setProjectId(editJob.projectId ?? '');
      setThreadTitleTemplate(editJob.threadTitleTemplate || '');
      setAgentAddress(editJob.agentAddress ?? '');
      setPromptTemplate(editJob.promptTemplate);
    } else {
      const defKind = cronjobModalState?.defaultKind ?? 'cron';
      const defThreadId = cronjobModalState?.defaultThreadId ?? writableThreads[0]?.id ?? '';
      setName('');
      setDescription('');
      setEnabled(true);
      setTriggerKind(defKind);
      setCronExpr('0 9 * * *');
      setTimezone(detectBrowserOffsetTz());
      setIntervalSecs(60);
      setPollUrl('');
      setPollMethod('GET');
      setPollTimeoutSecs(15);
      setPollCondition('on_change');
      setPollFireOnInitial(false);
      setPollMatchPattern('');
      setPollJsonPath('');
      setPollHeadersText('');
      setPollBody('');
      setTargetMode(defThreadId ? 'existing_thread' : 'new_thread');
      setThreadId(defThreadId);
      setProjectId('');
      setThreadTitleTemplate('');
      setAgentAddress(siteAgents[0]?.address ?? '');
      setPromptTemplate('');
    }
  }, [cronjobModalState, editJob, isOpen, siteAgents, writableThreads]);

  const timezoneChoices = useMemo(() => {
    if (TIMEZONE_OPTIONS.includes(timezone)) return TIMEZONE_OPTIONS;
    return [timezone, ...TIMEZONE_OPTIONS];
  }, [timezone]);

  const matchedPreset = useMemo(() => {
    const norm = cronExpr.trim();
    return CRON_PRESETS.find((p) => p.expr === norm)?.expr ?? '__custom__';
  }, [cronExpr]);

  const handleSubmit = async () => {
    setError(null);
    setSubmitting(true);
    const payload = {
      name: name.trim(),
      description: description.trim(),
      enabled,
      triggerKind,
      cronExpr: triggerKind === 'cron' ? cronExpr.trim() : '',
      timezone,
      intervalSecs: Math.max(5, Math.round(intervalSecs || 60)),
      targetMode,
      threadId: targetMode === 'existing_thread' ? threadId || null : null,
      projectId: targetMode === 'new_thread' ? projectId || null : null,
      threadTitleTemplate: threadTitleTemplate.trim(),
      agentAddress: agentAddress || null,
      promptTemplate: promptTemplate.trim(),
      pollUrl: triggerKind === 'url_poll' ? pollUrl.trim() : '',
      pollMethod,
      pollHeaders: parseHeaderLines(pollHeadersText),
      pollBody,
      pollTimeoutSecs: Math.max(1, Math.min(120, Math.round(pollTimeoutSecs || 15))),
      pollCondition,
      pollMatchPattern,
      pollJsonPath: pollJsonPath.trim(),
      pollFireOnInitial,
    };

    const res = editJob
      ? await updateCronjob(editJob.id, payload)
      : await createCronjob(payload);
    setSubmitting(false);
    if (res.error) {
      setError(res.error);
      return;
    }
    closeCronjobModal();
  };

  return (
    <Tearsheet
      open={isOpen}
      onClose={closeCronjobModal}
      hasCloseIcon
      closeIconDescription={tc('close')}
      label={t('modalLabel')}
      title={editJob ? t('modalEditTitle') : t('modalCreateTitle')}
      actions={[
        {
          kind: 'secondary',
          label: t('modalCancelBtn'),
          onClick: closeCronjobModal,
        },
        {
          kind: 'primary',
          label: editJob ? t('modalSaveSubmitBtn') : t('modalCreateSubmitBtn'),
          disabled:
            submitting ||
            !name.trim() ||
            !promptTemplate.trim() ||
            (triggerKind === 'url_poll' && !pollUrl.trim()) ||
            (targetMode === 'existing_thread' && !threadId),
          loading: submitting,
          onClick: () => void handleSubmit(),
        },
      ]}
    >
      <div className="cb-cron-modal-body">
        {error && (
          <InlineNotification
            kind="error"
            lowContrast
            hideCloseButton
            title="Error"
            subtitle={error}
          />
        )}

        <div className="cb-cron-modal-section">
          <div className="cb-cron-modal-row">
            <TextInput
              id={`${uid}-name`}
              data-modal-primary-focus
              labelText={t('fieldNameLabel')}
              placeholder={t('fieldNamePlaceholder')}
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
            <TextInput
              id={`${uid}-desc`}
              labelText={t('fieldDescLabel')}
              placeholder={t('fieldDescPlaceholder')}
              value={description}
              onChange={(e) => setDescription(e.target.value)}
            />
          </div>

          <Toggle
            id={`${uid}-enabled`}
            size="sm"
            labelText={t('fieldEnabledLabel')}
            labelA={t('statusPaused')}
            labelB={tc('enabled')}
            toggled={enabled}
            onToggle={(checked) => setEnabled(checked)}
          />
        </div>

        {/* Section 1: Trigger & Polling */}
        <div className="cb-cron-modal-section">
          <h3 className="cb-cron-modal-section-title">{t('sectionScheduleTitle')}</h3>

          <Select
            id={`${uid}-trigger-kind`}
            labelText={t('fieldTriggerKindLabel')}
            value={triggerKind}
            onChange={(e) => setTriggerKind(e.target.value as CronjobTriggerKind)}
          >
            <SelectItem value="cron" text={t('triggerKindCronOption')} />
            <SelectItem value="url_poll" text={t('triggerKindUrlPollOption')} />
          </Select>

          {triggerKind === 'cron' ? (
            <div className="cb-cron-modal-row">
              <Select
                id={`${uid}-cron-preset`}
                labelText={t('fieldCronPresetLabel')}
                value={matchedPreset}
                onChange={(e) => {
                  if (e.target.value !== '__custom__') {
                    setCronExpr(e.target.value);
                  }
                }}
              >
                {CRON_PRESETS.map((p) => (
                  <SelectItem
                    key={p.expr}
                    value={p.expr}
                    text={t(p.key as keyof (typeof CRONJOB_MESSAGES)['en'])}
                  />
                ))}
                <SelectItem value="__custom__" text={t('presetCustom')} />
              </Select>

              <TextInput
                id={`${uid}-cron-expr`}
                labelText={t('fieldCronExprLabel')}
                placeholder={t('fieldCronExprPlaceholder')}
                value={cronExpr}
                onChange={(e) => setCronExpr(e.target.value)}
              />

              <Select
                id={`${uid}-timezone`}
                labelText={t('fieldTimezoneLabel')}
                value={timezone}
                onChange={(e) => setTimezone(e.target.value)}
              >
                {timezoneChoices.map((tz) => (
                  <SelectItem key={tz} value={tz} text={tz} />
                ))}
              </Select>
            </div>
          ) : (
            <>
              <div className="cb-cron-modal-row">
                <TextInput
                  id={`${uid}-poll-url`}
                  labelText={t('fieldPollUrlLabel')}
                  placeholder={t('fieldPollUrlPlaceholder')}
                  value={pollUrl}
                  onChange={(e) => setPollUrl(e.target.value)}
                />

                <Select
                  id={`${uid}-poll-method`}
                  labelText={t('fieldPollMethodLabel')}
                  value={pollMethod}
                  onChange={(e) => setPollMethod(e.target.value === 'POST' ? 'POST' : 'GET')}
                >
                  <SelectItem value="GET" text="GET" />
                  <SelectItem value="POST" text="POST" />
                </Select>
              </div>

              <div className="cb-cron-modal-row">
                <NumberInput
                  id={`${uid}-interval-secs`}
                  label={t('fieldIntervalSecsLabel')}
                  min={5}
                  max={2592000}
                  step={15}
                  value={intervalSecs}
                  onChange={(_e, state) => {
                    const num = Number(state.value);
                    if (Number.isFinite(num)) setIntervalSecs(num);
                  }}
                />

                <NumberInput
                  id={`${uid}-poll-timeout`}
                  label={t('fieldPollTimeoutLabel')}
                  min={1}
                  max={120}
                  step={5}
                  value={pollTimeoutSecs}
                  onChange={(_e, state) => {
                    const num = Number(state.value);
                    if (Number.isFinite(num)) setPollTimeoutSecs(num);
                  }}
                />

                <Select
                  id={`${uid}-poll-cond`}
                  labelText={t('fieldPollConditionLabel')}
                  value={pollCondition}
                  onChange={(e) => setPollCondition(e.target.value as CronjobPollCondition)}
                >
                  <SelectItem value="on_change" text={t('condOnChange')} />
                  <SelectItem value="non_empty_2xx" text={t('condNonEmpty2xx')} />
                  <SelectItem value="contains" text={t('condContains')} />
                  <SelectItem value="json_match" text={t('condJsonMatch')} />
                </Select>
              </div>

              {pollCondition === 'on_change' && (
                <Toggle
                  id={`${uid}-fire-initial`}
                  size="sm"
                  labelText={t('fieldFireOnInitialLabel')}
                  labelA="No"
                  labelB="Yes"
                  toggled={pollFireOnInitial}
                  onToggle={(checked) => setPollFireOnInitial(checked)}
                />
              )}

              {pollCondition === 'contains' && (
                <TextInput
                  id={`${uid}-match-contains`}
                  labelText={t('fieldMatchPatternLabel')}
                  placeholder={t('fieldMatchPatternPlaceholderContains')}
                  value={pollMatchPattern}
                  onChange={(e) => setPollMatchPattern(e.target.value)}
                />
              )}

              {pollCondition === 'json_match' && (
                <div className="cb-cron-modal-row">
                  <TextInput
                    id={`${uid}-json-path`}
                    labelText={t('fieldJsonPathLabel')}
                    placeholder={t('fieldJsonPathPlaceholder')}
                    value={pollJsonPath}
                    onChange={(e) => setPollJsonPath(e.target.value)}
                  />
                  <TextInput
                    id={`${uid}-match-json`}
                    labelText={t('fieldMatchPatternLabel')}
                    placeholder={t('fieldMatchPatternPlaceholderJson')}
                    value={pollMatchPattern}
                    onChange={(e) => setPollMatchPattern(e.target.value)}
                  />
                </div>
              )}

              <TextArea
                id={`${uid}-poll-headers`}
                rows={2}
                labelText={t('fieldPollHeadersLabel')}
                placeholder={t('fieldPollHeadersPlaceholder')}
                value={pollHeadersText}
                onChange={(e) => setPollHeadersText(e.target.value)}
              />

              {pollMethod === 'POST' && (
                <TextArea
                  id={`${uid}-poll-body`}
                  rows={2}
                  labelText={t('fieldPollBodyLabel')}
                  placeholder={t('fieldPollBodyPlaceholder')}
                  value={pollBody}
                  onChange={(e) => setPollBody(e.target.value)}
                />
              )}
            </>
          )}
        </div>

        {/* Section 2: Target & Prompt */}
        <div className="cb-cron-modal-section">
          <h3 className="cb-cron-modal-section-title">{t('sectionTargetTitle')}</h3>

          <div className="cb-cron-modal-row">
            <Select
              id={`${uid}-target-mode`}
              labelText={t('fieldTargetModeLabel')}
              value={targetMode}
              onChange={(e) => setTargetMode(e.target.value as CronjobTargetMode)}
            >
              <SelectItem value="existing_thread" text={t('targetModeExistingOption')} />
              <SelectItem value="new_thread" text={t('targetModeNewOption')} />
            </Select>

            <Select
              id={`${uid}-target-agent`}
              labelText={t('fieldTargetAgentLabel')}
              value={agentAddress}
              onChange={(e) => setAgentAddress(e.target.value)}
            >
              <SelectItem value="" text={t('fieldTargetAgentAutoMention')} />
              {siteAgents.map((ag) => (
                <SelectItem
                  key={ag.address}
                  value={ag.address}
                  text={`@${ag.name}@${ag.site}${ag.harness ? ` (${ag.harness})` : ''}`}
                />
              ))}
            </Select>
          </div>

          {targetMode === 'existing_thread' ? (
            writableThreads.length > 0 ? (
              <Select
                id={`${uid}-target-thread`}
                labelText={t('fieldTargetThreadLabel')}
                value={threadId}
                onChange={(e) => setThreadId(e.target.value)}
              >
                {writableThreads.map((th) => (
                  <SelectItem
                    key={th.id}
                    value={th.id}
                    text={`#${th.iid} · ${th.title}`}
                  />
                ))}
              </Select>
            ) : (
              <InlineNotification
                kind="warning"
                lowContrast
                hideCloseButton
                title={t('fieldTargetThreadEmpty')}
              />
            )
          ) : (
            <div className="cb-cron-modal-row">
              <Select
                id={`${uid}-target-project`}
                labelText={t('fieldTargetProjectLabel')}
                value={projectId}
                onChange={(e) => setProjectId(e.target.value)}
              >
                <SelectItem value="" text={t('fieldTargetProjectNone')} />
                {writableProjects.map((proj) => (
                  <SelectItem key={proj.id} value={proj.id} text={proj.name} />
                ))}
              </Select>

              <TextInput
                id={`${uid}-thread-title-tpl`}
                labelText={t('fieldThreadTitleTemplateLabel')}
                placeholder={t('fieldThreadTitleTemplatePlaceholder')}
                value={threadTitleTemplate}
                onChange={(e) => setThreadTitleTemplate(e.target.value)}
              />
            </div>
          )}

          <TextArea
            id={`${uid}-prompt-template`}
            rows={5}
            labelText={t('fieldPromptTemplateLabel')}
            helperText={
              triggerKind === 'url_poll'
                ? t('templateVarsHintPoll')
                : t('templateVarsHintCron')
            }
            placeholder={
              triggerKind === 'url_poll'
                ? t('fieldPromptTemplatePlaceholderPoll')
                : t('fieldPromptTemplatePlaceholderCron')
            }
            value={promptTemplate}
            onChange={(e) => setPromptTemplate(e.target.value)}
          />
        </div>
      </div>
    </Tearsheet>
  );
}
