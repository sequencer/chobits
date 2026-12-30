import { useSliceT } from '../i18n/index';
import { THREAD_MESSAGES } from '../i18n/threadMessages';
import { hasRunProblem, runProblemMessage } from '../lib/runStatus';
import type { ThreadRunItem } from '../types/models';
import './RunProblem.scss';

/** Render plain text only. The provider message can include untrusted content. */
export function RunProblem({ run, detailed = false }: { run: ThreadRunItem; detailed?: boolean }) {
  const t = useSliceT(THREAD_MESSAGES);
  if (!hasRunProblem(run) && run.status !== 'cancelled') return null;
  const info = run.status === 'failed' ? run.failureInfo : undefined;
  const message = runProblemMessage(run);
  const explanation = info?.code === 'cyberPolicy' ? t('runCyberPolicy')
    : info?.code === 'usageLimitExceeded' ? t('runUsageLimit') : null;
  const title = run.status === 'uncertain' ? t('runUncertainReason')
    : run.status === 'cancelled' ? t('runEndedReason')
    : run.kind === 'summary_refresh' ? t('summaryRefreshFailed') : t('runFailureReason');
  const warning = run.status === 'uncertain' || run.status === 'cancelled';
  return (
    <div className="cb-run-problem" data-warning={warning} data-detailed={detailed}>
      <div className="cb-run-problem-head">
        <strong>{title}</strong>
        {info?.code && <code>{info.code}</code>}
        {typeof info?.willRetry === 'boolean' && <span>{t(info.willRetry ? 'runRetryYes' : 'runRetryNo')}</span>}
      </div>
      {explanation && <div>{explanation}</div>}
      {(detailed || !explanation) && <div className="cb-run-problem-message">{message ?? t('runNoFailureReason')}</div>}
      {detailed && info?.providerTurnId && (
        <div className="cb-run-problem-id">{t('providerTurnId')} <code>{info.providerTurnId}</code></div>
      )}
    </div>
  );
}
