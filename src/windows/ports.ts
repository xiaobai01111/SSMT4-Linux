import type { MetadataBrowserOfflineResult, MetadataHistoryPage, MetadataSafeRepairResult, MetadataStatus } from '../desktop/metadata.ts'
import type { Preferences } from '../desktop/preferences.ts'
import type { Operations, Report, Subscribe, WindowSession } from './contracts.ts'
import type { createMainWindow } from './mainWindow.ts'
import type { BrowserSource } from './browserSource.ts'
import { sameDocument } from '../shared/webAddress.ts'
import { withStartupNotices } from '../shared/metadataStatus.ts'
import { readBrowserSource } from './browserSource.ts'
import { bindNavigation, openExternal, openPath } from './navigation.ts'
import { viewerOpener } from './logViewer/window.ts'

type View = ReturnType<typeof createMainWindow>
// 普通状态、历史、离线核对和修复共用报告展示入口。
type Metadata = MetadataStatus | MetadataHistoryPage | MetadataSafeRepairResult | MetadataBrowserOfflineResult
interface Diagnostics {
  report: Report
  fail: Report
  quitting(): boolean
  subscribe: Subscribe
}

interface PortOptions extends Diagnostics {
  session: WindowSession
  operations: Operations
}

// 主窗口只提供打开入口，查看器单独获得绑定到自身文档的读取权限。
export function diagnosticPorts({ window, page, appearance, icon }: View, { report, quitting, fail, subscribe }: Diagnostics) {
  const contents = window.webContents
  bindNavigation(contents, url => sameDocument(url, page), report)
  contents.on('render-process-gone', (_event, { reason, exitCode }) => {
    // 正常关窗也会结束 Chromium 进程。仅运行中异常退出才中断桌面会话。
    if (reason === 'clean-exit' || (quitting() && reason === 'killed')) return
    const crash = ['crashed', 'oom'].includes(reason)
    fail({ event: crash ? 'renderer_crash' : 'renderer_gone', target: crash ? 'electron.crash' : 'electron.lifecycle', code: 'ELECTRON_RENDERER_GONE', message: '页面渲染进程异常退出' },
      new Error('reason=' + reason + ', exitCode=' + exitCode))
  })
  return {
    openViewer: viewerOpener(window, { language: appearance.language, icon, report, devTools: page.protocol === 'http:', subscribe }),
  }
}

// 启动提示只合并到显示副本，历史条目和不带报告的操作结果保持原样。
export function presentReport(value: Metadata, session: WindowSession) {
  if (!value || typeof value !== 'object') return value
  if ('report' in value && value.report) return { ...value, report: withStartupNotices(value.report, session) }
  if ('mode' in value && value.mode && Array.isArray(value.items)) return withStartupNotices(value, session)
  return value
}

// 仅交付通信端点与窗口操作回调，IPC 注册方不能获得窗口实例。
export function windowPorts(view: View, options: PortOptions) {
  const { contents, root, page, develop, initial, confirmRestart, chooseDirectory, pickers, displaySize } = view
  return {
    contents, root, page, initial, confirmRestart, chooseDirectory, pickers, displaySize,
    onboarding: develop && options.session.databaseReady,
    diagnostics: diagnosticPorts(view, options),
    flushBrowser: () => contents.session.flushStorageData(),
    openExternal, openPath, userQuit: () => view.lifecycle.userQuit(),
    presentMetadata: (value: Metadata) => presentReport(value, options.session),
    // 退出已开始时不得为历史来源再创建隐藏窗口。
    readBrowserSource: (source: BrowserSource) => !options.quitting() && readBrowserSource({
      owner: contents, source, createWindow: view.createSourceWindow,
    }),
    previewTitlebarHeight: view.appearance.previewTitlebarHeight,
    preferencesChanged(values: Preferences, key?: string) {
      view.appearance.apply(values)
      // 日志只记持久化写入的键名，避免暴露设置值。
      if (key) void options.operations('preferences')('INFO', 'saved', `已保存设置：${key}`)
    },
  }
}
