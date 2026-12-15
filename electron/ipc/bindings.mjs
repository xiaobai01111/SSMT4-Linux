import { bindOperation } from './request.mjs'
import { requestNative } from '../transport/native.mjs'
import { webAddress } from '../../src/shared/webAddress.ts'
import { authorizedFrame } from './frame.mjs'
import { bindDesktopDiagnostics } from './diagnostics/bindings.mjs'
import { bindDesktopLibrary } from './library/bindings.mjs'
import { accessPreferences, bindPreferences, bindAutostart, bindDownloadConfig } from './settings.mjs'
import { bindStorage } from './storage.mjs'
import { bindMetadata } from './recovery/metadata.mjs'
import { bindDiagnosticReport, bindPortableSettings } from './recovery/transfers.mjs'
import { bindBrowserStorage } from './recovery/browser-storage.mjs'
import { bindVersionCheck } from './version-check.mjs'
import { bindOnboarding, bindSystemInfo } from './probes.mjs'

// 同步 IPC 只返回前端已取得的本轮快照，启动请求不接受页面提供的参数。
export async function readRuntime(root) {
  const snapshot = await requestNative(root, ['runtime-declarations'], { timeout: 5000, maxBuffer: 16 * 1024 * 1024 })
  const table = value => value && typeof value === 'object' && !Array.isArray(value)
  if (!table(snapshot?.modulePaths) || !table(snapshot?.data)) throw new Error('运行快照回执无效')
  return snapshot
}

function bindWindow(view, { root, session, logger, downloads, restart, operations, runtimeDeclarations, ...diagnostics }) {
  const { page, contents, confirmRestart, openPath, openExternal } = view
  // 仅传递启动时已经就绪的静态声明。同步请求不读盘、不调用业务服务。
  contents.ipc.on('ssmt4:runtime-declarations', (event, variant) => {
    if (!authorizedFrame(contents, page, event)) {
      event.returnValue = null
      return
    }
    event.returnValue = variant === 'modules' ? runtimeDeclarations.modules : runtimeDeclarations.legacy
  })
  // 只转发当前主文档的退出请求，实际确认流程与托盘共用。
  contents.ipc.on('ssmt4:quit', event => {
    if (authorizedFrame(contents, page, event)) void view.userQuit()
  })
  // 只把真实原档案交给观测桥；报告中的其他源不触发 Chromium 重启。
  const browserStorage = session.observeBrowser ? bindBrowserStorage(contents, page, {
    root, sessionId: session.sessionId, onRecovery: restart, onClosed: view.flushBrowser,
  }) : undefined
  bindWebLinks(contents, page, { open: openExternal })
  bindWindowPreferences(view)
  // 窗口权限须在页面脚本运行前注册。重定向也要核对目的文档。
  bindDesktopDiagnostics(contents, page, { ...diagnostics, logger, ...view.diagnostics })
  bindDesktopLibrary(contents, page, { root, openPath, writer: logger, operations, pickers: view.pickers, displaySize: view.displaySize, browserContext: browserStorage?.context })
  downloads.bind(contents, page)
  bindDownloadConfig(contents, page, { root })
  bindSystemInfo(contents, page, root)
  bindAutostart(contents, page, { root })
  bindStorage(contents, page, {
    root, restart: confirmRestart,
    choose: view.chooseDirectory,
  })
  bindVersionCheck(contents, page, {
    log: operations('version_check'),
    // 程序发布页只能从最近一次成功检测的回执中打开。
    root, openConfig: openPath, openRelease: openExternal,
  })
  return browserStorage
}

export function connectMainWindow(view, { session, logger, downloads, restart, quit, operations, ...diagnostics }) {
  const { root, contents, page, pickers, confirmRestart, onboarding } = view
  const browserStorage = bindWindow(view, { root, session, logger, downloads, restart, operations, ...diagnostics })
  // 临时档案没有观测句柄，也不能把空的页面值交给恢复命令。
  bindMetadata(contents, page, {
    root, session, restart: confirmRestart, checkBrowser: sample => browserStorage?.check(sample),
    readBrowserSource: view.readBrowserSource, presentMetadata: view.presentMetadata,
  })
  bindDiagnosticReport(contents, page, { root, chooseDirectory: pickers.directory })
  bindPortableSettings(contents, page, { root, chooseSettings: pickers.settings })
  // 只有前端启动握手显式请求的开发窗口才获得引导端口。
  if (onboarding) bindOnboarding(contents, page, { root, quit })
  // 页面首次观测前，退出路径必须已经取得本窗口的封存句柄。
  return browserStorage
}

function bindWindowPreferences({ root, contents, page, initial, preferencesChanged, previewTitlebarHeight }) {
  bindPreferences(contents, page, {
    root, initial,
    access: async (args, id) => {
      const values = await accessPreferences(root, args, id)
      preferencesChanged(values, args[0])
      return values
    },
    previewTitlebarHeight,
  })
}

export function bindWebLinks(contents, page, { open }) {
  // 离开应用文档的帧和子帧均不能借此调用系统协议处理器。
  bindOperation(contents, { page, channel: 'ssmt4:open-web-link', denied: false }, (_event, value) => {
    const address = webAddress(value)
    if (!address) return false
    // 系统未配置浏览器时，页面保留原地址和本次操作的诊断号。
    return {
      module: 'electron', event: 'web_link', code: 'ELECTRON_WEB_LINK', failure: 'ELECTRON_WEB_LINK',
      run: () => Promise.resolve(open(address)).then(() => true),
    }
  })
}
