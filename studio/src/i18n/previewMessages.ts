import { definePairs } from './common';

export const PREVIEW_MESSAGES = definePairs({
  admin: ['预览插件', 'Preview plugins'],
  adminHelp: ['为本站所有有工作区写入权限的成员启用。禁用将立即停止该插件的所有预览。', 'Enable plugins for workspace writers at this site. Disabling a plugin stops all its previews immediately.'],
  disabled: ['此站点尚未启用预览插件。', 'No preview plugins are enabled at this site.'],
  title: ['预览', 'Preview'], start: ['启动预览', 'Start preview'], starting: ['正在启动…', 'Starting…'],
  launching: ['在工作区中启动应用', 'Launch in this workspace'],
  error: ['预览出错', 'Preview error'], retry: ['重试', 'Retry'],
  name: ['名称', 'Name'], new: ['新建预览', 'New preview'], stop: ['停止预览', 'Stop preview'],
  external: ['在新标签页打开', 'Open in a new tab'], refresh: ['重新加载', 'Reload'],
  full: ['全屏', 'Full screen'], recent: ['本机历史', 'Recent on this browser'],
  save: ['在此浏览器中记住输入', 'Remember inputs on this browser'],
  demoWarning: ['静态演示使用内置示例。不会执行命令、监听文件或重建模型。请勿输入密钥。', 'This static demo uses bundled examples. Commands, file watching and model rebuilds are simulated. Keep secrets out of inputs.'],
  warning: ['请勿在命令中包含密钥。预览仅能访问工作区和已安装的工具，无外网连接。', 'Keep secrets out of commands. Previews run offline with workspace files and installed tools.'],
  historyHint: ['点击以检查输入并重新启动。', 'Select an entry to review and relaunch.'],
  pin: ['置顶', 'Pin'], unpin: ['取消置顶', 'Unpin'], remove: ['从历史中删除', 'Remove from history'],
  clear: ['清空历史', 'Clear history'], failedSave: ['无法保存浏览器历史。', 'Could not save browser history.'],
  files: ['每行一个工作区相对路径，或从下方选择文件。', 'Enter one workspace path per line or select files below.'],
  optional: ['可选', 'optional'], choose: ['工作区文件', 'Workspace files'],
  active: ['运行中的预览', 'Running previews'], off: ['关闭', 'Off'], on: ['开启', 'On'],
});
