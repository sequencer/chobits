import type { Identity, SiteInfo, ThreadAccessInfo, ThreadRunItem } from '../types/models';

export type Locale = 'zh-CN' | 'en';
export type TranslationParams = Record<string, string | number>;
export interface SliceCatalog<K extends string> { 'zh-CN': Record<K, string>; en: Record<K, string>; }

/** Define a compile-time checked bilingual UI message catalog (`zh-CN` & `en`). */
export function defineSliceCatalog<const Zh extends Record<string, string>>(
  zh: Zh,
  en: Record<keyof Zh, string>,
): SliceCatalog<Extract<keyof Zh, string>> {
  return { 'zh-CN': zh, en } as SliceCatalog<Extract<keyof Zh, string>>;
}

/** Define a bilingual catalog from compact `[zh-CN, en]` tuple pairs. */
export function definePairs<const T extends Record<string, readonly [string, string]>>(
  pairs: T,
): SliceCatalog<Extract<keyof T, string>> {
  const zh = {} as Record<string, string>;
  const en = {} as Record<string, string>;
  for (const [k, [z, e]] of Object.entries(pairs)) { zh[k] = z; en[k] = e; }
  return { 'zh-CN': zh, en } as SliceCatalog<Extract<keyof T, string>>;
}

/** Substitute `{param}` placeholders into a translated template string. */
export function interpolate(template: string, params?: TranslationParams): string {
  if (!params) return template;
  return template.replace(/\{(\w+)\}/g, (match, key: string) => {
    const value = params[key];
    return value === undefined ? match : String(value);
  });
}

export const DROPDOWN_MESSAGES = definePairs({
  'open.menu': ['打开菜单', 'Open menu'],
  'close.menu': ['关闭菜单', 'Close menu'],
  'clear.selection': ['清除所选项', 'Clear selected item'],
  'clear.all': ['清除全部所选项', 'Clear selected items'],
});

export const COMMON_MESSAGES = definePairs({
  roleCreator: ["创建者", "Creator"], roleAdmin: ["管理员", "Admin"], roleMemberTalk: ["成员 · 可发言", "Member · Talk"],
  roleMemberRead: ["成员 · 只读", "Member · Read-only"], rolePublicTalk: ["公开 · 可发言", "Public · Talk"], roleNoAccess: ["无权限", "No access"],
  statusOpen: ["开启", "Open"], statusClosed: ["已关闭", "Closed"], statusActive: ["活跃", "Active"], statusArchived: ["已归档", "Archived"],
  statusUnknown: ["未知", "Unknown"],
  statusOnline: ["在线", "Online"], statusDegraded: ["降级", "Degraded"], statusOffline: ["离线", "Offline"], statusIdle: ["空闲", "Idle"],
  statusBusy: ["忙碌", "Busy"], runRunning: ["运行中", "running"], runCompleted: ["已完成", "completed"], runFailed: ["失败", "failed"],
  runCancelled: ["已取消", "cancelled"], runSessionLost: ["会话丢失", "session lost"], runUncertain: ["状态不确定", "uncertain"], runExpired: ["已过期", "expired"],
  kindHuman: ["用户", "Human"], kindAgent: ["智能体", "Agent"], permAdmin: ["管理员", "Admin"], permTalk: ["可发言", "Talk"], permRead: ["只读", "Read-only"],
  cancel: ["取消", "Cancel"], close: ["关闭", "Close"], save: ["保存", "Save"], enabled: ["已启用", "Enabled"],
  yes: ["是", "Yes"], no: ["否", "No"], errorTitle: ["错误", "Error"], deletedAccount: ["已删除账号", "Deleted account"],
  emptySelectThread: ["请从左侧栏选择或新建一个话题。", "Select or create a thread from the sidebar."], threadPrefix: ["话题 #{iid}", "Thread #{iid}"],
});

export type CommonKey = Extract<keyof (typeof COMMON_MESSAGES)['zh-CN'], string>;

const ROLE_KEYS: Record<ThreadAccessInfo['roleLabel'], CommonKey> = {
  Creator: 'roleCreator', Admin: 'roleAdmin', 'Member · Talk': 'roleMemberTalk',
  'Member · Read-only': 'roleMemberRead', 'Public · Talk': 'rolePublicTalk', 'No access': 'roleNoAccess',
};
const RUN_KEYS: Record<ThreadRunItem['status'], CommonKey> = {
  running: 'runRunning', completed: 'runCompleted', failed: 'runFailed', cancelled: 'runCancelled',
  session_lost: 'runSessionLost', uncertain: 'runUncertain', expired: 'runExpired',
};
const SITE_KEYS: Record<SiteInfo['status'], CommonKey> = {
  online: 'statusOnline', degraded: 'statusDegraded', offline: 'statusOffline', unknown: 'statusUnknown',
};
const IDENTITY_KEYS: Record<Identity['status'], CommonKey> = {
  online: 'statusOnline', idle: 'statusIdle', busy: 'statusBusy', offline: 'statusOffline', archived: 'statusArchived', reserved: 'statusIdle',
};

export const translateRoleLabel = (roleLabel: ThreadAccessInfo['roleLabel'], tc: (k: CommonKey) => string): string => tc(ROLE_KEYS[roleLabel]);
export const translateRunStatus = (status: ThreadRunItem['status'], tc: (k: CommonKey) => string): string => tc(RUN_KEYS[status]);
export const translateSiteStatus = (status: SiteInfo['status'], tc: (k: CommonKey) => string): string => tc(SITE_KEYS[status]);
export const translateIdentityStatus = (status: Identity['status'], tc: (k: CommonKey) => string): string => tc(IDENTITY_KEYS[status]);
