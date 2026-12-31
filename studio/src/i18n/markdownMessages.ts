import { definePairs } from './common';

export const MARKDOWN_MESSAGES = definePairs({
  mermaidLabel: ['mermaid', 'mermaid'],
  mermaidDiagramAria: ['Mermaid 图表', 'Mermaid diagram'],
  mermaidShowSource: ['查看源码', 'View source'],
  mermaidShowDiagram: ['查看图表', 'View diagram'],
  mermaidCopy: ['复制源码', 'Copy source'],
  mermaidCopied: ['已复制源码', 'Source copied'],
  mermaidDownload: ['下载图表', 'Download diagram'],
  mermaidDownloadSvg: ['下载为 SVG', 'Download as SVG'],
  mermaidDownloadPng: ['下载为 PNG', 'Download as PNG'],
  mermaidDownloadMmd: ['下载为 MMD', 'Download as MMD'],
  mermaidFullscreen: ['全屏查看', 'View fullscreen'],
  mermaidExitFullscreen: ['退出全屏', 'Exit fullscreen'],
  mermaidZoomIn: ['放大', 'Zoom in'],
  mermaidZoomOut: ['缩小', 'Zoom out'],
  mermaidResetView: ['重置视图', 'Reset view'],
  mermaidEmpty: ['Mermaid 图表内容为空', 'Empty Mermaid diagram'],
  mermaidLoading: ['正在渲染图表…', 'Rendering diagram…'],
  mermaidStreaming: ['正在接收 Mermaid 图表…', 'Streaming Mermaid diagram…'],
  mermaidErrorTitle: ['Mermaid 图表渲染失败', 'Failed to render Mermaid diagram'],
  mermaidRetry: ['重试', 'Retry'],
  codeLabel: ['代码', 'code'],
  codeWrap: ['自动换行', 'Wrap lines'],
  codeUnwrap: ['取消换行', 'Unwrap lines'],
  codeFullscreen: ['全屏查看', 'View fullscreen'],
  codeExitFullscreen: ['退出全屏', 'Exit fullscreen'],
  codeZoomIn: ['放大字号', 'Increase font size'],
  codeZoomOut: ['缩小字号', 'Decrease font size'],
  codeResetZoom: ['重置字号', 'Reset font size'],
});

export type MarkdownMessageKey = Extract<keyof (typeof MARKDOWN_MESSAGES)['zh-CN'], string>;
