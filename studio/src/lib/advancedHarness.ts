import catalog from './harnessFields.json';
import inventory from './harnessIndex.json';
import type { AgentOption, AgentHarnessConfig } from '../types/models';

type Kind = AgentHarnessConfig['kind'];
export interface Field {
  section: string;
  zh: string;
  en: string;
  native?: string;
  hintZh?: string;
  hintEn?: string;
  type: string;
  limit?: number;
  choices?: string[];
  min?: number;
  max?: number;
}

export const fields: Record<Kind, Record<string, Field>> = catalog;
export const settingIndex: Record<Kind, string[]> = inventory;
const aliases: Record<Kind, Record<string, string>> = {
  codex: {
    instructions: 'systemPrompt',
    developer_instructions: 'developerInstructions',
    service_tier: 'serviceTier',
  },
  claude: {
    '--system-prompt-file': 'systemPrompt',
    '--append-system-prompt-file': 'appendSystemPrompt',
    '--agent': 'agent',
    autoCompactWindow: 'autocompact',
    '--fallback-model': 'fallbackModel',
    '--verbose': 'verbose',
    '--disallowedTools': 'permissions.deny',
  },
  agy: {
    '--server': 'serverMode',
    '--no-server': 'serverMode',
    '--dangerously-skip-permissions': 'requireApproval',
  },
  meka: {},
};
export const basicKeys = {
  codex:
    'model model_verbosity model_reasoning_effort model_reasoning_summary web_search sandbox_mode',
  claude: 'model --model --tools --allowedTools --effort effortLevel --disable-slash-commands',
  agy: 'model --model --effort --agent --mode agentMode --sandbox enableTerminalSandbox --print-timeout',
  meka: 'profile project permission',
};

export function indexedName(kind: Kind, native: string) {
  return (
    aliases[kind][native] ??
    Object.entries(fields[kind]).find(([key, f]) => key === native || f.native === native)?.[0]
  );
}

export function editAdvanced(options: AgentHarnessConfig, key: string, value?: AgentOption) {
  const advanced = { ...options.advanced };
  if (value === '' || value === undefined) delete advanced[key];
  else advanced[key] = value;
  const next = { ...options, advanced: Object.keys(advanced).length ? advanced : undefined };
  if (next.kind === 'meka' && advanced.clearProject) next.project = null;
  return next;
}

export function fieldError(field: Field, value: AgentOption | undefined, zh: boolean): string {
  if (value === undefined) return '';
  if (
    typeof value === 'number' &&
    (!Number.isInteger(value) || value < field.min! || value > field.max!)
  )
    return (zh ? '允许的整数范围 ' : 'Integer range ') + field.min + ' – ' + field.max;
  if (typeof value !== 'string') return '';
  if (!value.trim()) return zh ? '清空该项或输入有效内容' : 'Clear the field or enter a value';
  if (field.type === 'schema') {
    try {
      const parsed = JSON.parse(value);
      if (!parsed || Array.isArray(parsed) || typeof parsed !== 'object') throw Error();
    } catch {
      return zh ? '需要有效的 JSON 对象' : 'Enter a valid JSON object';
    }
  }
  if (['domains', 'filenames', 'list'].includes(field.type)) {
    const items = value
      .split('\n')
      .map((s) => s.trim())
      .filter(Boolean);
    if (items.length > field.limit!) return (zh ? '最多行数 ' : 'Maximum lines ') + field.limit;
    if (
      field.type === 'domains' &&
      items.some(
        (s) =>
          s.length > 253 ||
          s.split('.').some((p) => !/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i.test(p)),
      )
    )
      return zh ? '每行一个域名，省略协议和路径' : 'Use hostnames without scheme or path';
    if (field.type === 'filenames' && items.some((s) => !/^[\w][\w.-]{0,127}$/.test(s)))
      return zh ? '需要文件名，请勿输入路径' : 'Use filenames without paths';
  }
  return '';
}
