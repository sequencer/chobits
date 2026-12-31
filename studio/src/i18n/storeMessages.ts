import { definePairs, interpolate, type Locale, type TranslationParams } from './common';

export const STORE_MESSAGES = definePairs({
  permAdmin: ['管理员', 'Admin'],
  permTalk: ['可发言', 'Talk'],
  permRead: ['只读', 'Read'],
  defaultThreadTitle: ['新建话题', 'New thread'],
  agentNameInvalidChars: [
    '名称只能包含字母、数字、点、下划线或连字符',
    'Name may only contain letters, numbers, dots, underscores, or hyphens',
  ],
  agentNameDuplicate: [
    '站点 {site} 上已存在同名身份 "{name}"（含已归档智能体）',
    'An identity named "{name}" already exists on site {site} (including archived agents)',
  ],
  selectWorkerRequired: ['请选择一个可用的 Worker 资源', 'Please choose an available Worker resource'],
  spawnAgentFailed: ['创建智能体失败', 'Failed to spawn agent'],
  agentNotFound: ['未找到智能体 {address}', 'Agent {address} not found'],
  updateAgentFailed: ['更新智能体失败', 'Failed to update agent'],
  defaultProjectName: ['未命名项目', 'Untitled project'],
  planUnavailable: ['此话题的计划已无法编辑，请刷新项目后重试。', 'You can no longer edit this plan. Refresh the project and try again.'],
  defaultProjectDesc: ['由 {owner} 管理的共享协作工作区', 'Shared collaborative workspace managed by {owner}'],
  defaultWikiGroup: ['概览与入门', 'Overview & Getting Started'],
  defaultWikiTitle: ['{name} · Wiki 首页', '{name} · Wiki Home'],
  defaultWikiAdminLabel: ['管理员', 'Admin'],
  defaultWikiPageGroup: ['概览与规范', 'Overview & Specs'],
  defaultWikiPageTitle: ['未命名 Wiki 页面', 'Untitled Wiki Page'],
  evGrantedProjectPerm: [
    '授予 {target} 在 {project} 中的{permission}权限',
    'Granted {target} {permission} permission in {project}',
  ],
  evUpdatedProjectPerm: [
    '将 {target} 的项目权限更新为{permission}',
    'Updated {target} project permission to {permission}',
  ],
  evRemovedProjectMember: ['将 {target} 移出项目 {project}', 'Removed {target} from project {project}'],
  evMovedToProject: ['将话题移入项目「{project}」', 'Moved thread into project "{project}"'],
  evMovedOutOfProject: [
    '将话题移出项目，转为直接参与者对话',
    'Removed thread from project into direct participants conversation',
  ],
  evPinnedThread: ['置顶了话题 #{iid}', 'Pinned thread #{iid}'],
  evUnpinnedThread: ['取消置顶了话题 #{iid}', 'Unpinned thread #{iid}'],
  evClosedThread: ['关闭了话题 #{iid}', 'Closed thread #{iid}'],
  evReopenedThread: ['重新开启了话题 #{iid}', 'Reopened thread #{iid}'],
  evSetSummaryAgent: ['将话题摘要智能体设为 {agent}', 'Set thread summary agent to {agent}'],
  evSetSummaryAuto: [
    '将话题摘要切换为自动跟随活跃会话 (/btw)',
    'Switched thread summary to auto-follow active session (/btw)',
  ],
  evSubscribedThread: ['订阅了该话题', 'Subscribed to this thread'],
  evUnsubscribedThread: ['取消订阅该话题', 'Unsubscribed from this thread'],
  evUnsubscribedTarget: ['取消了 {target} 的订阅', 'Unsubscribed {target}'],
  evUpdatedAgentPolicy: ['将 {target} 的触发策略更改为 {policy}', 'Changed trigger policy for {target} to {policy}'],
  evJoinedSubscribed: ['加入并订阅了该话题', 'Joined and subscribed to this thread'],
  evCannotNotifyNonMember: ['无法通知 {target}（非项目成员）', 'Cannot notify {target} (not a project member)'],
  evMentionedSubscribed: ['提及并订阅了 {target}', 'Mentioned and subscribed {target}'],
  evAutoSubscribedAgent: ['自动订阅了 {target}（策略：mention）', 'Auto-subscribed {target} (policy: mention)'],
  evSkippedWake: ['在 #{seq} 中跳过了唤醒：{targets}', 'Skipped waking in #{seq}: {targets}'],
  evSteerPreview: ['由 {actor} 实时引导：{instruction}', 'Steered live by {actor}: {instruction}'],
  evCancelledDuration: ['已取消', 'Cancelled'],
  evCancelledRun: ['取消了运行 {runId} ({agent})', 'Cancelled run {runId} ({agent})'],
  defaultPauseReason: ['人工暂停外发', 'Outbound paused manually'],
  actionErrorTitle: ['操作失败', 'Action failed'],
  draftConflict: ['另一处已更改草稿，本次未保存。请复制当前内容后重新打开。', 'The draft changed elsewhere. Copy your edits before reopening it.'],
  actionErrorFallback: ['无法保存更改，已同步最新状态。', 'Could not save changes; synced latest state.'],
  workspaceVersionChanged: ['{path} 的文件版本已更改。你的编辑已保留，请检查后重试。', 'The file version of {path} has changed. Your edits are retained. Review them before retrying.'],
  workspaceUnavailableError: [
    '工作区服务 (Aigis) 暂时不可用，普通文本协作不受影响。你的草稿和文件选择已保留，请稍后重试。',
    'Aigis workspace service is temporarily unavailable. Text collaboration continues normally; your draft and file selection are preserved—please retry later.',
  ],
  workspaceDisabledError: [
    '当前站点已禁用工作区服务 (Aigis)，文本协作和附件分享仍可正常使用。',
    'Aigis workspace service is disabled on this site. Text collaboration and attachments remain available.',
  ],
  shareUnavailableError: [
    '附件存储服务 (Babylon) 暂时不可用，普通文本发帖不受影响。你的草稿和文件选择已保留，请稍后重试。',
    'Babylon storage service is temporarily unavailable. Ordinary text posts still work; your draft and file selection are preserved—please retry later.',
  ],
  stageExpiredError: [
    '暂存的附件已超过 24 小时并失效。草稿内容已保留，请移除并重新附加文件后再发送。',
    'A staged attachment expired after 24 hours. Your draft is preserved—remove and re-attach the file before sending.',
  ],
  serviceDegradedWorkspace: ['Aigis 不可用', 'Aigis unavailable'],
  serviceDegradedShare: ['Babylon 不可用', 'Babylon unavailable'],
  serviceDegradedBoth: ['Aigis 与 Babylon 不可用', 'Aigis & Babylon unavailable'],
  serviceDisabledWorkspace: ['Aigis 已禁用', 'Aigis disabled'],
  retryUploadBtn: ['重试上传', 'Retry upload'],
});

export type StoreMessageKey = keyof (typeof STORE_MESSAGES)['zh-CN'];

export function tStore(locale: Locale, key: StoreMessageKey, params?: TranslationParams): string {
  return interpolate(STORE_MESSAGES[locale][key], params);
}
