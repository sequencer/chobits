import type { AgentHarnessConfig, WorkerResource } from '../types/models';

export type HarnessAdapterKind = AgentHarnessConfig['kind'];

export const harnessNames: Record<HarnessAdapterKind, string> = {
  codex: 'Codex',
  claude: 'Claude Code',
  agy: 'Antigravity',
  omp: 'Oh My Pi',
  meka: 'Meka',
};

export const harnessDocs: Record<HarnessAdapterKind, string> = {
  codex: 'https://developers.openai.com/codex/config-reference/',
  claude: 'https://code.claude.com/docs/en/cli-reference',
  agy: 'https://antigravity.google/docs/cli/reference/',
  omp: 'https://github.com/can1357/oh-my-pi',
  meka: 'https://docs.meka.bot/usage/http-api.html',
};

export const claudeToolNames = [
  'Read',
  'Glob',
  'Grep',
  'Edit',
  'Write',
  'NotebookEdit',
  'Bash',
] as const;

export const ompToolNames = [
  'read',
  'bash',
  'edit',
  'write',
  'grep',
  'find',
  'ls',
] as const;

export function adapterKind(raw?: string | null): HarnessAdapterKind | null {
  const norm = raw?.trim().toLowerCase() ?? '';
  if (norm === 'codex' || norm.startsWith('codex-')) return 'codex';
  if (norm === 'claude' || norm === 'claude-code' || norm.startsWith('claude-')) return 'claude';
  if (norm === 'agy' || norm === 'antigravity' || norm.startsWith('agy-')) return 'agy';
  if (norm === 'omp' || norm === 'oh-my-pi' || norm.startsWith('omp-')) return 'omp';
  if (norm === 'meka') return 'meka';
  return null;
}

export function defaultConfigForKind(kind: HarnessAdapterKind): AgentHarnessConfig {
  switch (kind) {
    case 'codex':
      return { kind: 'codex', webSearch: null, verbosity: null, summary: null, coldStart: false };
    case 'claude':
      return { kind: 'claude', disabledTools: [], disableSkills: false, coldStart: false };
    case 'agy':
      return { kind: 'agy', agent: null, mode: null, timeoutSeconds: null, sandbox: false };
    case 'omp':
      return { kind: 'omp', disabledTools: [], coldStart: false };
    case 'meka':
      return { kind: 'meka', profile: null, project: null, timeoutSeconds: null };
  }
}

export function configFor(
  worker?: Pick<WorkerResource, 'harness'> | null,
  existing?: AgentHarnessConfig | null,
  fallbackHarness?: string | null,
): AgentHarnessConfig | undefined {
  const kind = adapterKind(worker?.harness ?? fallbackHarness ?? existing?.kind);
  if (!kind) return undefined;
  const base = defaultConfigForKind(kind);
  if (existing && existing.kind === kind) {
    return { ...base, ...existing } as AgentHarnessConfig;
  }
  return base;
}

export function toggleTool(disabled: readonly string[], tool: string): string[] {
  return disabled.includes(tool) ? disabled.filter((t) => t !== tool) : [...disabled, tool];
}

export function countHarnessOverrides(cfg?: AgentHarnessConfig | null): number {
  if (!cfg) return 0;
  let count = Object.keys(cfg.advanced ?? {}).length;
  switch (cfg.kind) {
    case 'codex':
      if (cfg.webSearch) count += 1;
      if (cfg.verbosity) count += 1;
      if (cfg.summary) count += 1;
      if (cfg.coldStart) count += 1;
      break;
    case 'claude':
      if (cfg.disabledTools?.length) count += 1;
      if (cfg.disableSkills) count += 1;
      if (cfg.coldStart) count += 1;
      break;
    case 'agy':
      if (cfg.agent) count += 1;
      if (cfg.mode) count += 1;
      if (cfg.timeoutSeconds) count += 1;
      if (cfg.sandbox) count += 1;
      break;
    case 'omp':
      if (cfg.disabledTools?.length) count += 1;
      if (cfg.coldStart) count += 1;
      break;
    case 'meka':
      if (cfg.profile) count += 1;
      if (cfg.project) count += 1;
      if (cfg.timeoutSeconds) count += 1;
      break;
  }
  return count;
}

export function hasCustomInstructions(cfg?: AgentHarnessConfig | null): boolean {
  const adv = cfg?.advanced;
  if (!adv) return false;
  return Boolean(
    adv.systemPrompt ||
      adv.appendSystemPrompt ||
      adv.developerInstructions ||
      adv.promptPrefix ||
      adv.promptSuffix,
  );
}
