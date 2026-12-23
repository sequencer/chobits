import type {
  Identity,
  SiteInfo,
  ThreadAccessInfo,
  ThreadRunItem,
} from '../types/models';

export type Locale = 'zh-CN' | 'en';

export type TranslationParams = Record<string, string | number>;

export interface SliceCatalog<K extends string> {
  'zh-CN': Record<K, string>;
  en: Record<K, string>;
}

/** Define a compile-time checked bilingual UI message catalog (`zh-CN` & `en`). */
export function defineSliceCatalog<const Zh extends Record<string, string>>(
  zh: Zh,
  en: Record<keyof Zh, string>,
): SliceCatalog<Extract<keyof Zh, string>> {
  return {
    'zh-CN': zh,
    en,
  } as SliceCatalog<Extract<keyof Zh, string>>;
}

/** Substitute `{param}` placeholders into a translated template string. */
export function interpolate(template: string, params?: TranslationParams): string {
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, key: string) => {
    const value = params[key];
    return value === undefined ? match : String(value);
  });
}

export const COMMON_MESSAGES = defineSliceCatalog(
  {
    roleCreator: '创建者',
    roleAdmin: '管理员',
    roleMemberTalk: '成员 · 可发言',
    roleMemberRead: '成员 · 只读',
    rolePublicTalk: '公开 · 可发言',
    roleNoAccess: '无权限',
    statusOpen: '开启',
    statusClosed: '已关闭',
    statusActive: '活跃',
    statusArchived: '已归档',
    statusOnline: '在线',
    statusDegraded: '降级',
    statusOffline: '离线',
    statusIdle: '空闲',
    statusBusy: '忙碌',
    runRunning: '运行中',
    runCompleted: '已完成',
    runFailed: '失败',
    runCancelled: '已取消',
    runSessionLost: '会话丢失',
    runUncertain: '状态不确定',
    runExpired: '已过期',
    kindHuman: '用户',
    kindAgent: '智能体',
    permAdmin: '管理员',
    permTalk: '可发言',
    permRead: '只读',
    cancel: '取消',
    close: '关闭',
    save: '保存',
    enabled: '已启用',
    emptySelectThread: '请从左侧栏选择或新建一个话题。',
    threadPrefix: '话题 #{iid}',
  },
  {
    roleCreator: 'Creator',
    roleAdmin: 'Admin',
    roleMemberTalk: 'Member · Talk',
    roleMemberRead: 'Member · Read-only',
    rolePublicTalk: 'Public · Talk',
    roleNoAccess: 'No access',
    statusOpen: 'Open',
    statusClosed: 'Closed',
    statusActive: 'Active',
    statusArchived: 'Archived',
    statusOnline: 'Online',
    statusDegraded: 'Degraded',
    statusOffline: 'Offline',
    statusIdle: 'Idle',
    statusBusy: 'Busy',
    runRunning: 'running',
    runCompleted: 'completed',
    runFailed: 'failed',
    runCancelled: 'cancelled',
    runSessionLost: 'session lost',
    runUncertain: 'uncertain',
    runExpired: 'expired',
    kindHuman: 'Human',
    kindAgent: 'Agent',
    permAdmin: 'Admin',
    permTalk: 'Talk',
    permRead: 'Read-only',
    cancel: 'Cancel',
    close: 'Close',
    save: 'Save',
    enabled: 'Enabled',
    emptySelectThread: 'Select or create a thread from the sidebar.',
    threadPrefix: 'Thread #{iid}',
  },
);

export type CommonKey = Extract<keyof (typeof COMMON_MESSAGES)['zh-CN'], string>;

export function translateRoleLabel(
  roleLabel: ThreadAccessInfo['roleLabel'],
  tc: (k: CommonKey) => string,
): string {
  switch (roleLabel) {
    case 'Creator':
      return tc('roleCreator');
    case 'Admin':
      return tc('roleAdmin');
    case 'Member · Talk':
      return tc('roleMemberTalk');
    case 'Member · Read-only':
      return tc('roleMemberRead');
    case 'Public · Talk':
      return tc('rolePublicTalk');
    case 'No access':
      return tc('roleNoAccess');
  }
}

export function translateRunStatus(
  status: ThreadRunItem['status'],
  tc: (k: CommonKey) => string,
): string {
  switch (status) {
    case 'running':
      return tc('runRunning');
    case 'completed':
      return tc('runCompleted');
    case 'failed':
      return tc('runFailed');
    case 'cancelled':
      return tc('runCancelled');
    case 'session_lost':
      return tc('runSessionLost');
    case 'uncertain':
      return tc('runUncertain');
    case 'expired':
      return tc('runExpired');
  }
}

export function translateSiteStatus(
  status: SiteInfo['status'],
  tc: (k: CommonKey) => string,
): string {
  switch (status) {
    case 'online':
      return tc('statusOnline');
    case 'degraded':
      return tc('statusDegraded');
    case 'offline':
      return tc('statusOffline');
  }
}

export function translateIdentityStatus(
  status: Identity['status'],
  tc: (k: CommonKey) => string,
): string {
  switch (status) {
    case 'online':
      return tc('statusOnline');
    case 'idle':
      return tc('statusIdle');
    case 'busy':
      return tc('statusBusy');
    case 'archived':
      return tc('statusArchived');
  }
}
