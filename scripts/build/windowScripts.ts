// 经典脚本的文件名由 HTML 和预加载路径决定，构建与窗口测试共用同一份入口清单。
export const windowScripts = {
  'notification.js': 'shared/notification.ts',
  'live.js': 'windows/logViewer/live.ts',
  'history.js': 'windows/logViewer/history.ts',
  'render.cjs': 'windows/startupRescue/render.ts',
}
