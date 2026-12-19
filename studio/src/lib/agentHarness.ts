import type { AgentHarnessConfig, WorkerResource } from '../types/models';

export const harnessNames = {
  codex: 'Codex',
  agy: 'Antigravity',
  claude: 'Claude Code',
  meka: 'Meka',
};
export const harnessDocs = {
  codex: 'https://developers.openai.com/codex/config-reference/',
  agy: 'https://antigravity.google/docs/cli/reference/',
  claude: 'https://code.claude.com/docs/en/cli-reference',
  meka: 'https://docs.meka.bot/usage/http-api.html',
};
export const effortLevels = {
  codex: ['none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max', 'ultra'],
  agy: ['none', 'low', 'medium', 'high', 'xhigh', 'max'],
  claude: ['low', 'medium', 'high', 'xhigh', 'max'],
  meka: ['none', 'low', 'medium', 'high', 'xhigh', 'max'],
};

export function adapterFor(worker?: WorkerResource): AgentHarnessConfig['kind'] | undefined {
  if (worker?.agentDefaults) return worker.agentDefaults.kind;
  switch (worker?.harness) {
    case 'claude-code':
      return 'claude';
    case 'antigravity':
      return 'agy';
    case 'codex':
    case 'agy':
    case 'claude':
    case 'meka':
      return worker.harness;
    default:
      return undefined;
  }
}

export function configFor(
  worker: WorkerResource | undefined,
  value?: AgentHarnessConfig,
): AgentHarnessConfig | undefined {
  const kind = adapterFor(worker);
  if (!kind) return;
  return value?.kind === kind ? value : { kind };
}

export const toolNames = ['Read', 'Glob', 'Grep', 'Edit', 'Write', 'NotebookEdit', 'Bash'];
export function toggleTool(disabled: string[], name: string): string[] {
  return disabled.includes(name) ? disabled.filter((t) => t !== name) : [...disabled, name];
}
