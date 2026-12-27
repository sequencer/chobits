import { upsertById } from '../studioHelpers';
import * as api from '../httpClient';
import type { StudioApi } from '../studioContext';
import { runCatch, type ActionServices } from './services';

type Dependencies = Pick<ActionServices, 'setCronjobs' | 'setCronjobModalState'>;

export function createCronjobActions({ setCronjobs, setCronjobModalState }: Dependencies) {
  return {
    openCronjobModal(options) {
      setCronjobModalState({ open: true, editJob: options?.editJob ?? null, defaultKind: options?.defaultKind ?? 'cron', defaultThreadId: options?.defaultThreadId ?? null });
    },
    closeCronjobModal() { setCronjobModalState({ open: false }); },

    createCronjob: (input) => runCatch(async () => { const job = await api.apiCreateCronjob(input); setCronjobs((p) => upsertById(p, job, true)); return { job }; }),
    updateCronjob: (jobId, patch) => runCatch(async () => { const job = await api.apiUpdateCronjob(jobId, patch); setCronjobs((p) => p.map((j) => (j.id === job.id ? job : j))); return { job }; }),
    deleteCronjob: (jobId) => runCatch(async () => { await api.apiDeleteCronjob(jobId); setCronjobs((p) => p.filter((j) => j.id !== jobId)); return { deleted: true }; }),
    runCronjobNow: (jobId, forcePrompt = false) => runCatch(async () => {
      const res = await api.apiRunCronjobNow(jobId, forcePrompt);
      setCronjobs((p) => p.map((j) => (j.id === res.job.id ? res.job : j)));
      return { job: res.job, run: res.run };
    }),
    fetchCronjobRuns: (jobId) => runCatch(async () => {
      const detail = await api.fetchCronjobDetail(jobId);
      setCronjobs((p) => p.map((j) => (j.id === detail.job.id ? detail.job : j)));
      return { runs: detail.runs };
    }),
  } satisfies Partial<StudioApi>;
}
